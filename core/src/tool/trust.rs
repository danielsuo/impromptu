//! Canonical pure, fail-closed Store trust classification for the active turn's trusted config
//! (`TurnStoreTrust`, `classify_turn_store_trust`, `classify_turn_store_trust_at`).

use super::abi::{
    validate_turn_store_shape, ContextToolExt, DoorClass, FuncToolExt, TrustedConfig,
};
use crate::Context;
use serde_json::{json, Map, Value};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::time::{SystemTime, UNIX_EPOCH};

/// Host-only trusted-config key carrying a locally verified owner approval receipt unlocking
/// host-local tool execution for one matching shared Store attachment.
pub const TRUSTED_SHARED_EXECUTION_APPROVAL: &str = "shared_execution_approval";

/// Host-only trusted-config key carrying the stamped `turn_store` scope object.
pub const TRUSTED_TURN_STORE_KEY: &str = "turn_store";

/// Host-only trusted-config key carrying the configured `stores` attachment map.
pub const TRUSTED_STORES_KEY: &str = "stores";

const STORE_PROFILE_PERSONAL: &str = "personal";
const STORE_PROFILE_SHARED: &str = "shared";

/// Host-derived trust classification for the active turn's Store binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnStoreTrust {
    /// Unscoped local turn, or a turn whose active Store is `personal`.
    Personal {
        origin_alias: Option<String>,
        origin_primary: bool,
    },
    /// Well-formed shared (non-personal) Store turn.
    Shared {
        origin_alias: String,
        origin_primary: bool,
        host_execution_allowed: bool,
    },
    /// Malformed `turn_store` or `trusted["stores"]` metadata; always clamped fail-closed and
    /// never unlocked by `shared_execution` or a local approval receipt.
    Malformed {
        reason: &'static str,
    },
}

impl TurnStoreTrust {
    /// Returns `true` for any shared or malformed (non-personal) turn, even when host execution
    /// is explicitly opted in.
    pub const fn is_shared(&self) -> bool {
        !matches!(self, Self::Personal { .. })
    }

    /// Returns `true` when host-local tools must be clamped on this turn.
    pub const fn is_host_clamped(&self) -> bool {
        matches!(self, Self::Shared { host_execution_allowed: false, .. } | Self::Malformed { .. })
    }

    /// Returns `true` when the turn's origin Store is the primary attachment.
    pub const fn is_origin_primary(&self) -> bool {
        match self {
            Self::Personal { origin_primary, .. } | Self::Shared { origin_primary, .. } => {
                *origin_primary
            }
            Self::Malformed { .. } => false,
        }
    }

    /// Returns `true` strictly for a personal primary (or unscoped local) turn.
    pub const fn is_personal_primary(&self) -> bool {
        matches!(self, Self::Personal { origin_primary: true, .. })
    }
}

fn parse_opt_bool(entry: &Map<String, Value>, key: &str, default: bool) -> Option<bool> {
    match entry.get(key) {
        None | Some(Value::Null) => Some(default),
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => None,
    }
}

/// Returns `true` when a trusted `stores` entry resolves to a personal primary Store.
pub fn store_entry_is_personal(entry: &Value, host_primary: bool, origin_remote: bool) -> bool {
    if !host_primary {
        return false;
    }
    match entry.get("profile") {
        None | Some(Value::Null) => !origin_remote,
        Some(Value::String(p)) => p.trim() == STORE_PROFILE_PERSONAL,
        Some(_) => false,
    }
}

/// Returns the first `stores` entry explicitly marked `primary: true`, falling back to the first
/// entry in map order.
pub fn primary_store_entry(map: &Map<String, Value>) -> Option<(&str, &Value)> {
    map.iter()
        .find(|(_, v)| v.get("primary").and_then(Value::as_bool) == Some(true))
        .or_else(|| map.iter().next())
        .map(|(k, v)| (k.as_str(), v))
}

fn current_unix_ms() -> Option<i64> {
    let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(elapsed.as_millis()).ok()
}

fn has_valid_shared_execution_approval(
    trusted: &BTreeMap<String, Value>,
    origin_alias: &str,
    expected_uid: Option<&str>,
    now_ms: impl FnOnce() -> Option<i64>,
) -> bool {
    let Some(obj) = trusted.get(TRUSTED_SHARED_EXECUTION_APPROVAL).and_then(Value::as_object)
    else {
        return false;
    };
    if obj.get("verified").and_then(Value::as_bool) != Some(true) {
        return false;
    }
    if obj.get("store_alias").and_then(Value::as_str) != Some(origin_alias) {
        return false;
    }
    if obj.get("receipt").and_then(Value::as_str).is_none_or(|r| r.trim().is_empty()) {
        return false;
    }
    match obj.get("store_uid") {
        None | Some(Value::Null) => {}
        Some(Value::String(raw)) => {
            let uid = raw.trim();
            if uid.is_empty() || expected_uid != Some(uid) {
                return false;
            }
        }
        Some(_) => return false,
    }
    match obj.get("expires_at_ms") {
        None | Some(Value::Null) => true,
        Some(Value::Number(n)) => {
            let Some(exp) = n.as_i64() else {
                return false;
            };
            now_ms().is_some_and(|now| exp > now)
        }
        Some(_) => false,
    }
}

fn parse_entry_profile(entry: &Map<String, Value>) -> Result<Option<&str>, &'static str> {
    match entry.get("profile") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(p)) => match p.trim() {
            STORE_PROFILE_PERSONAL => Ok(Some(STORE_PROFILE_PERSONAL)),
            STORE_PROFILE_SHARED => Ok(Some(STORE_PROFILE_SHARED)),
            _ => Err("invalid profile in trusted stores"),
        },
        Some(_) => Err("malformed profile in trusted stores"),
    }
}

fn parse_entry_uid(entry: &Map<String, Value>) -> Result<Option<&str>, &'static str> {
    match entry.get("store_uid") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.trim()).filter(|u| !u.is_empty())),
        Some(_) => Err("malformed store_uid in trusted stores"),
    }
}

fn classify_turn_store_trust_with_clock(
    trusted: &BTreeMap<String, Value>,
    now_ms: impl FnOnce() -> Option<i64>,
) -> TurnStoreTrust {
    let has_turn_store = trusted.get(TRUSTED_TURN_STORE_KEY).is_some_and(|v| !v.is_null());
    let stores = match trusted.get(TRUSTED_STORES_KEY) {
        None | Some(Value::Null) => None,
        Some(Value::Object(m)) => (!m.is_empty() || has_turn_store).then_some(m),
        Some(_) => return TurnStoreTrust::Malformed { reason: "malformed trusted stores map" },
    };
    let pri_alias = stores.and_then(primary_store_entry).map(|(k, _)| k);

    if let Some(raw) = trusted.get(TRUSTED_TURN_STORE_KEY).filter(|v| !v.is_null()) {
        let Some(obj) = raw.as_object() else {
            return TurnStoreTrust::Malformed { reason: "malformed trusted turn_store scope" };
        };
        if validate_turn_store_shape(obj).is_err()
            || ["origin_alias", "origin_profile", "acl_hash"]
                .iter()
                .any(|k| obj.get(*k).is_some_and(|v| !v.is_string()))
        {
            return TurnStoreTrust::Malformed { reason: "malformed trusted turn_store scope" };
        }
        let origin_alias = match obj.get("origin_alias") {
            Some(Value::String(s)) => s.as_str(),
            _ => "",
        };
        if !TrustedConfig::is_valid_store_alias(origin_alias) {
            return TurnStoreTrust::Malformed {
                reason: "missing or invalid turn_store.origin_alias",
            };
        }
        let scope_profile = match obj.get("origin_profile") {
            Some(Value::String(p)) => match p.trim() {
                STORE_PROFILE_PERSONAL => STORE_PROFILE_PERSONAL,
                STORE_PROFILE_SHARED => STORE_PROFILE_SHARED,
                _ => {
                    return TurnStoreTrust::Malformed {
                        reason: "missing or invalid turn_store.origin_profile",
                    };
                }
            },
            _ => {
                return TurnStoreTrust::Malformed {
                    reason: "missing or invalid turn_store.origin_profile",
                };
            }
        };
        let scope_uid = obj
            .get("origin_uid")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|u| !u.is_empty());
        let (host_primary, origin_primary, entry_profile, shared_exec, eff_uid) =
            if let Some(map) = stores {
                let Some(entry_val) = map.get(origin_alias) else {
                    return TurnStoreTrust::Malformed {
                        reason: "unknown turn_store.origin_alias",
                    };
                };
                let Some(entry) = entry_val.as_object() else {
                    return TurnStoreTrust::Malformed { reason: "malformed trusted store entry" };
                };
                let is_pri_slot = pri_alias == Some(origin_alias);
                let (Some(hp), Some(_)) = (
                    parse_opt_bool(entry, "primary", is_pri_slot),
                    parse_opt_bool(entry, "remote", false),
                ) else {
                    return TurnStoreTrust::Malformed { reason: "malformed trusted store entry" };
                };
                let ep = match parse_entry_profile(entry) {
                    Ok(p) => p,
                    Err(reason) => return TurnStoreTrust::Malformed { reason },
                };
                let host_uid = match parse_entry_uid(entry) {
                    Ok(u) => u,
                    Err(reason) => return TurnStoreTrust::Malformed { reason },
                };
                if let (Some(hu), Some(su)) = (host_uid, scope_uid) {
                    if hu != su {
                        return TurnStoreTrust::Malformed {
                            reason: "turn_store.origin_uid mismatches trusted store_uid",
                        };
                    }
                }
                let exec = entry.get("shared_execution").and_then(Value::as_bool) == Some(true);
                // Require an explicit `primary: false` outside the primary slot before treating a
                // shared turn as non-primary so routerless agent_send cannot fall through locally.
                let explicit_non_primary =
                    entry.get("primary").and_then(Value::as_bool) == Some(false) && !is_pri_slot;
                (hp, !explicit_non_primary, ep, exec, host_uid.or(scope_uid))
            } else {
                // Without a trusted stores map, fail closed as primary so shared agent_send cannot
                // fall through to unrouted local delivery.
                (true, true, None, false, scope_uid)
            };
        if scope_profile == STORE_PROFILE_PERSONAL
            && host_primary
            && entry_profile != Some(STORE_PROFILE_SHARED)
        {
            return TurnStoreTrust::Personal {
                origin_alias: Some(origin_alias.to_string()),
                origin_primary,
            };
        }
        let approved =
            has_valid_shared_execution_approval(trusted, origin_alias, eff_uid, now_ms);
        return TurnStoreTrust::Shared {
            origin_alias: origin_alias.to_string(),
            origin_primary,
            host_execution_allowed: shared_exec || approved,
        };
    }

    let Some(map) = stores else {
        return TurnStoreTrust::Personal { origin_alias: None, origin_primary: true };
    };
    let Some((alias, entry_val)) = primary_store_entry(map) else {
        return TurnStoreTrust::Personal { origin_alias: None, origin_primary: true };
    };
    if !TrustedConfig::is_valid_store_alias(alias) {
        return TurnStoreTrust::Malformed { reason: "invalid primary alias in trusted stores" };
    }
    let Some(entry) = entry_val.as_object() else {
        return TurnStoreTrust::Malformed { reason: "malformed primary entry in trusted stores" };
    };
    let (Some(host_primary), Some(remote)) =
        (parse_opt_bool(entry, "primary", true), parse_opt_bool(entry, "remote", false))
    else {
        return TurnStoreTrust::Malformed { reason: "malformed primary entry in trusted stores" };
    };
    if let Err(reason) = parse_entry_profile(entry) {
        return TurnStoreTrust::Malformed { reason };
    }
    let host_uid = match parse_entry_uid(entry) {
        Ok(u) => u,
        Err(reason) => return TurnStoreTrust::Malformed { reason },
    };
    if store_entry_is_personal(entry_val, host_primary, remote) {
        return TurnStoreTrust::Personal {
            origin_alias: Some(alias.to_string()),
            origin_primary: true,
        };
    }
    let shared_exec = entry.get("shared_execution").and_then(Value::as_bool) == Some(true);
    let approved = has_valid_shared_execution_approval(trusted, alias, host_uid, now_ms);
    // Absent turn_store always routes through the fallback primary slot, so keep origin_primary
    // true to block shared agent_send until primary routing is hardened.
    TurnStoreTrust::Shared {
        origin_alias: alias.to_string(),
        origin_primary: true,
        host_execution_allowed: shared_exec || approved,
    }
}

/// Classifies the active turn's Store trust from a trusted-config map fail-closed without ever
/// clamping a `personal` primary solely on `origin_remote` or `provenance`.
///
/// Reads `SystemTime::now()` only when validating a numeric `expires_at_ms` on
/// [`TRUSTED_SHARED_EXECUTION_APPROVAL`].
pub fn classify_turn_store_trust(trusted: &BTreeMap<String, Value>) -> TurnStoreTrust {
    classify_turn_store_trust_with_clock(trusted, current_unix_ms)
}

/// Deterministic, clock-free counterpart to [`classify_turn_store_trust`].
///
/// Passing `now_ms = None` fails closed whenever [`TRUSTED_SHARED_EXECUTION_APPROVAL`] specifies a
/// numeric `expires_at_ms` (matching an unavailable or pre-epoch wall clock).
pub fn classify_turn_store_trust_at(
    trusted: &BTreeMap<String, Value>,
    now_ms: Option<i64>,
) -> TurnStoreTrust {
    classify_turn_store_trust_with_clock(trusted, || now_ms)
}

const META_PLUGIN: &str = "plugin";

/// Canonical `plugin_state` key storing sticky and turn-scoped cross-store-read taint metadata.
pub const POLICY_TAINT_STATE_KEY: &str = "policy.taint";

tokio::task_local! {
    static ACTIVE_TOOL_CALL_TURN: u64;
    static CROSS_STORE_ONE_WAY_CONFIRMED: Cell<bool>;
}

/// Runs `fut` with `turn` recorded as the task-local active tool-call turn number.
pub async fn scope_tool_call_turn<F, R>(turn: u64, fut: F) -> R
where
    F: Future<Output = R>,
{
    ACTIVE_TOOL_CALL_TURN.scope(turn, fut).await
}

/// Returns the task-local active tool-call turn number installed by [`scope_tool_call_turn`].
pub fn current_tool_call_turn() -> Option<u64> {
    ACTIVE_TOOL_CALL_TURN.try_with(|t| *t).ok()
}

/// Runs `fut` with a fresh, initially-false task-local cross-store `DoorClass::OneWay`
/// confirmation flag so authorizers and `tool.call` policy hooks do not double-prompt.
pub async fn scope_cross_store_one_way_confirmed<F, R>(fut: F) -> R
where
    F: Future<Output = R>,
{
    CROSS_STORE_ONE_WAY_CONFIRMED.scope(Cell::new(false), fut).await
}

/// Records that the currently executing single tool authorization obtained explicit interactive
/// owner confirmation for a `DoorClass::OneWay` call after a cross-store read, preventing
/// double-prompting between tool authorizers and `tool.call` policy hooks.
pub fn mark_cross_store_one_way_confirmed() {
    let _ = CROSS_STORE_ONE_WAY_CONFIRMED.try_with(|c| c.set(true));
}

/// Returns `true` when the currently executing single tool authorization has already recorded
/// explicit owner confirmation via [`mark_cross_store_one_way_confirmed`].
pub fn is_cross_store_one_way_confirmed() -> bool {
    CROSS_STORE_ONE_WAY_CONFIRMED.try_with(Cell::get).unwrap_or(false)
}

/// Returns `true` when a `policy.taint` JSON value encodes full sticky taint.
pub fn taint_value_is_full(v: &Value) -> bool {
    v.as_bool() == Some(true) || v.get("tainted").and_then(Value::as_bool) == Some(true)
}

fn safe_tool_label(name: &str) -> &str {
    if !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        name
    } else {
        "<invalid>"
    }
}

fn deny_shared_tool(trust: &TurnStoreTrust, tool_name: &str) -> String {
    let label = safe_tool_label(tool_name);
    match trust {
        TurnStoreTrust::Personal { .. } => {
            format!("permission denied: shared-store turn blocks tool '{label}'")
        }
        TurnStoreTrust::Shared { origin_alias, .. } => format!(
            "permission denied: shared-store turn (origin='{origin_alias}') blocks host-local tool '{label}' without host shared_execution=true or a verified local owner approval receipt"
        ),
        TurnStoreTrust::Malformed { reason } => {
            format!("permission denied: shared-store clamp blocked '{label}' ({reason})")
        }
    }
}

#[derive(Clone, Copy)]
enum ToolPluginMeta<'a> {
    Untagged,
    Named(&'a str),
    Invalid,
}

fn tool_plugin_meta_in_ctx<'a>(ctx: &'a Context, name: &str) -> ToolPluginMeta<'a> {
    let Some(func) = ctx.funcs.iter().find(|f| f.is_tool() && f.name == name) else {
        return ToolPluginMeta::Untagged;
    };
    match func.meta.get(META_PLUGIN) {
        None | Some(Value::Null) => ToolPluginMeta::Untagged,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                ToolPluginMeta::Invalid
            } else {
                ToolPluginMeta::Named(trimmed)
            }
        }
        Some(_) => ToolPluginMeta::Invalid,
    }
}

fn plugin_matches(meta: ToolPluginMeta<'_>, allow_untagged: bool, allowed: &[&str]) -> bool {
    match meta {
        ToolPluginMeta::Untagged => allow_untagged,
        ToolPluginMeta::Named(p) => allowed.contains(&p),
        ToolPluginMeta::Invalid => false,
    }
}

fn is_allowlisted_shared_tool(
    trust: &TurnStoreTrust,
    name: &str,
    plugin: ToolPluginMeta<'_>,
) -> bool {
    if !trust.is_host_clamped() {
        return true;
    }
    match name {
        // Store-routed agent_list always carries a Store/Swarm plugin tag; Spawn's in-memory
        // agent_list (plugin="spawn" or untagged direct registration) stays blocked.
        "agent_list" => plugin_matches(plugin, false, &["store_client", "store", "actor_bridge", "swarm"]),
        // agent_send is allowed only on explicitly non-primary shared turns; primary and malformed
        // turns stay blocked until primary route_agent_send_for_store is hardened.
        "agent_send" => {
            matches!(trust, TurnStoreTrust::Shared { origin_primary: false, .. })
                && plugin_matches(plugin, true, &["spawn", "actor_bridge", "swarm"])
        }
        "event_emit" | "events_since" | "node_put" | "node_get" | "node_query" | "node_tag"
        | "node_untag" | "tags_list" | "node_delete" | "edge_put" | "edge_delete" | "edge_list"
        | "commit" | "tags_apply" | "tags_query" => {
            plugin_matches(plugin, true, &["store_client", "store", "exec_plugins"])
        }
        "node_readiness" | "store_reply" | "store_conversation" | "store_fork"
        | "store_branch_lineage" | "tags_merge" | "tags_similar" | "node_merge"
        | "channel_subscribe" | "channel_unsubscribe" | "store_react" | "set_waiting_on"
        | "store_migrate" | "set_working_on" => {
            plugin_matches(plugin, true, &["actor_bridge", "swarm", "store_client", "exec_plugins"])
        }
        "task_create" | "task_update" | "task_get" | "task_list" | "task_review" | "task_link"
        | "task_decide" | "task_organize" | "task_readiness" | "task_migrate" => {
            plugin_matches(plugin, true, &["tasks", "exec_plugins"])
        }
        "view_class_list" | "view_class_get" | "view_class_save" | "view_class_fork"
        | "view_class_revert" | "view_class_delete_plan" | "view_class_delete"
        | "view_class_restore" | "view_class_approve_staged" | "view_instance_list"
        | "view_instance_create" | "view_instance_update" | "view_instance_move"
        | "view_instance_delete" | "view_instance_select" | "view_record_list"
        | "view_record_save" | "view_record_delete" | "view_annotation_list"
        | "view_annotation_save" | "view_annotation_delete" | "view_saved_filter_list"
        | "view_saved_filter_save" | "view_saved_filter_delete" | "view_rollup_list"
        | "view_rollup_save" | "view_rollup_delete" | "view_trigger_list"
        | "view_trigger_save" | "view_trigger_presence" | "view_trigger_delete"
        | "view_recover" => plugin_matches(plugin, true, &["views", "exec_plugins"]),
        "diff_list" | "diff_snapshot" | "diff_ingest_snapshot" | "diff_capture" | "diff_file"
        | "diff_tour" | "diff_progress" | "diff_review" | "diff_ingest_review"
        | "diff_submit_review" | "diff_comment_reply" | "diff_mark_addressed"
        | "diff_comment_resolve" => plugin_matches(plugin, true, &["diff", "exec_plugins"]),
        "knowledge_create" | "knowledge_update" | "knowledge_read" | "knowledge_search" => {
            plugin_matches(plugin, true, &["knowledge", "exec_plugins"])
        }
        "feedback_submit" | "feedback_list" => {
            plugin_matches(plugin, true, &["feedback", "exec_plugins"])
        }
        "cron_trigger_upsert" | "cron_trigger_pause" | "cron_trigger_resume"
        | "cron_trigger_delete" | "cron_trigger_get" | "cron_trigger_list" => {
            plugin_matches(plugin, true, &["cron", "exec_plugins"])
        }
        "elevation_request" | "elevation_drop" | "elevation_list" => {
            plugin_matches(plugin, true, &["elevations", "services", "exec_plugins"])
        }
        "get_input" | "wait" | "request_tool_access" => {
            plugin_matches(plugin, true, &["services", "tool_policy", "host_tools", "exec_plugins"])
        }
        "tool_search" | "tool_execute" => {
            plugin_matches(plugin, true, &["codemode", "exec_plugins"])
        }
        "return_output" => plugin_matches(plugin, true, &["turn", "host_tools"]),
        _ => false,
    }
}

fn is_absent_or_blank_str(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        Some(_) => false,
    }
}

fn is_absent_or_empty_array(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::Array(a)) => a.is_empty(),
        Some(_) => false,
    }
}

fn check_shared_turn_tool_args(name: &str, args: &Value) -> Result<(), String> {
    if args.is_null() {
        return Ok(());
    }
    if !args.is_object() {
        return Err(format!(
            "permission denied: shared-store turn requires object arguments for '{}'",
            safe_tool_label(name)
        ));
    }
    let deny_arg = |field: &str| {
        Err(format!(
            "permission denied: shared-store turn forbids host-local argument '{field}' on '{name}'"
        ))
    };
    match name {
        "agent_send" => {
            if let Some(raw) = args.get("principal").filter(|v| !v.is_null()) {
                let Some(s) = raw.as_str() else {
                    return Err("permission denied: shared-store turn requires string agent_send principal".into());
                };
                if let Some((scheme, _)) = s.trim().split_once("://") {
                    if !matches!(scheme, "agent" | "human") {
                        return Err("permission denied: shared-store turn restricts agent_send principal to agent://, human://, or bare principals".into());
                    }
                }
            }
        }
        "wait" if !is_absent_or_empty_array(args.get("commands")) => {
            return deny_arg("commands");
        }
        "store_migrate" if !is_absent_or_blank_str(args.get("backup_path")) => {
            return deny_arg("backup_path");
        }
        "diff_snapshot" | "diff_file" | "diff_tour" | "diff_capture" => {
            if !is_absent_or_blank_str(args.get("repo_root")) {
                return deny_arg("repo_root");
            }
            if let Some(raw) = args.get("change_ref").filter(|v| !v.is_null()) {
                let scheme_ok = raw
                    .as_str()
                    .and_then(|s| s.trim().split_once(':'))
                    .is_some_and(|(scheme, _)| {
                        let lc = scheme.to_ascii_lowercase();
                        if name == "diff_capture" {
                            lc == "patch"
                        } else {
                            matches!(lc.as_str(), "patch" | "review" | "github" | "forge")
                        }
                    });
                if !scheme_ok {
                    return Err(format!(
                        "permission denied: shared-store turn forbids local-VCS or unsupported change_ref scheme on '{name}'"
                    ));
                }
            }
        }
        "view_trigger_save"
        | "cron_trigger_upsert"
        | "cron_trigger_pause"
        | "cron_trigger_resume"
        | "cron_trigger_delete"
        | "cron_trigger_get"
        | "cron_trigger_list"
            if args.get("cmd").is_some_and(|v| !v.is_null()) =>
        {
            return deny_arg("cmd");
        }
        "view_recover"
            if !matches!(
                args.get("reconcile_mirrors"),
                None | Some(Value::Null) | Some(Value::Bool(false))
            ) =>
        {
            return deny_arg("reconcile_mirrors");
        }
        "view_class_save"
            if !is_absent_or_empty_array(args.pointer("/data_ownership/owned_data/markdown_paths"))
                || !is_absent_or_empty_array(
                    args.pointer("/spec/data_ownership/owned_data/markdown_paths"),
                ) =>
        {
            return deny_arg("markdown_paths");
        }
        _ => {}
    }
    Ok(())
}

fn plugin_meta_from_opt(plugin: Option<&str>) -> ToolPluginMeta<'_> {
    match plugin {
        None => ToolPluginMeta::Untagged,
        Some(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                ToolPluginMeta::Invalid
            } else {
                ToolPluginMeta::Named(trimmed)
            }
        }
    }
}

/// Returns `true` when `name` (with optional `plugin` tag) is permitted under `trust`.
pub fn is_shared_turn_tool_allowed(
    trust: &TurnStoreTrust,
    name: &str,
    plugin: Option<&str>,
) -> bool {
    is_allowlisted_shared_tool(trust, name, plugin_meta_from_opt(plugin))
}

/// Returns `true` when `name` is permitted on `ctx`'s active turn using its registered
/// `func.meta["plugin"]` tag.
pub fn is_shared_turn_tool_allowed_in_ctx(ctx: &Context, name: &str) -> bool {
    let trust = classify_turn_store_trust(&ctx.trusted());
    is_allowlisted_shared_tool(&trust, name, tool_plugin_meta_in_ctx(ctx, name))
}

/// Enforces the shared-Store tool allowlist and host-path/command argument clamp for an explicit
/// `trusted` map and `plugin` tag.
pub fn check_shared_turn_tool_call(
    trusted: &BTreeMap<String, Value>,
    name: &str,
    plugin: Option<&str>,
    args: &Value,
) -> Result<(), String> {
    let trust = classify_turn_store_trust(trusted);
    if !trust.is_host_clamped() {
        return Ok(());
    }
    if !is_allowlisted_shared_tool(&trust, name, plugin_meta_from_opt(plugin)) {
        return Err(deny_shared_tool(&trust, name));
    }
    check_shared_turn_tool_args(name, args)
}

/// Enforces the shared-Store tool allowlist and host-path/command argument clamp against `ctx`
/// (using the registered `func.meta["plugin"]` tag when present).
pub fn check_shared_turn_tool_call_in_ctx(
    ctx: &Context,
    name: &str,
    args: &Value,
) -> Result<(), String> {
    let trust = classify_turn_store_trust(&ctx.trusted());
    if !trust.is_host_clamped() {
        return Ok(());
    }
    if !is_allowlisted_shared_tool(&trust, name, tool_plugin_meta_in_ctx(ctx, name)) {
        return Err(deny_shared_tool(&trust, name));
    }
    check_shared_turn_tool_args(name, args)
}

/// Intersects `base` (or all candidate tools from `doors` and `tool_specs` when `None`) with
/// the shared-Store allowlist whenever `ctx`'s active turn is host-clamped.
pub fn filter_shared_turn_tool_names_for_specs(
    ctx: &Context,
    tool_specs: &[Value],
    doors: &BTreeMap<String, DoorClass>,
    base: Option<Vec<String>>,
) -> Option<Vec<String>> {
    let trust = classify_turn_store_trust(&ctx.trusted());
    if !trust.is_host_clamped() {
        return base;
    }
    let candidates: Vec<String> = match base {
        Some(names) => names,
        None => {
            let mut all: BTreeSet<String> = doors.keys().cloned().collect();
            for spec in tool_specs {
                if let Some(n) = spec["name"].as_str().filter(|s| !s.is_empty()) {
                    all.insert(n.to_string());
                }
            }
            all.into_iter().collect()
        }
    };
    Some(
        candidates
            .into_iter()
            .filter(|n| is_allowlisted_shared_tool(&trust, n, tool_plugin_meta_in_ctx(ctx, n)))
            .collect(),
    )
}

fn is_cross_store_transfer_tool(tool_name: &str) -> bool {
    matches!(tool_name, "store_promote" | "store_save_to_personal")
}

/// Returns a `"<tool>:<alias>"` taint source when a read or cross-store transfer tool on a
/// `personal` turn targeted a non-origin shared or non-primary Store attachment.
pub fn cross_store_read_source(
    ctx: &Context,
    tool_name: &str,
    door: DoorClass,
    args: &Value,
) -> Option<String> {
    let is_transfer = is_cross_store_transfer_tool(tool_name);
    if door != DoorClass::Read && !is_transfer && !matches!(tool_name, "wait" | "agent_list") {
        return None;
    }
    let trusted = ctx.trusted();
    let TurnStoreTrust::Personal { origin_alias: Some(origin), .. } =
        classify_turn_store_trust(&trusted)
    else {
        return None;
    };
    let raw_val = if is_transfer {
        args.get("from_store")
    } else {
        args.get("store")
            .or_else(|| (tool_name == "feedback_list").then(|| args.get("store_id")).flatten())
    };
    let raw_store = raw_val.and_then(Value::as_str)?.trim();
    if raw_store.is_empty() {
        return None;
    }
    let target = raw_store.strip_prefix("store:").unwrap_or(raw_store);
    if !TrustedConfig::is_valid_store_alias(target) || target == origin {
        return None;
    }
    let has_turn_store = trusted.get(TRUSTED_TURN_STORE_KEY).is_some_and(|v| !v.is_null());
    if let Some(map) = trusted
        .get(TRUSTED_STORES_KEY)
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty())
    {
        match map.get(target) {
            Some(entry) => {
                let pri_alias = primary_store_entry(map).map(|(k, _)| k);
                let is_primary = entry
                    .get("primary")
                    .and_then(Value::as_bool)
                    .unwrap_or(pri_alias == Some(target));
                let is_remote = entry.get("remote").and_then(Value::as_bool).unwrap_or(false);
                if store_entry_is_personal(entry, is_primary, is_remote) {
                    return None;
                }
            }
            None if !has_turn_store => return None,
            None => {}
        }
    }
    Some(format!("{}:{target}", safe_tool_label(tool_name)))
}

/// Returns the [`cross_store_read_source`] for a non-denied tool outcome, also tainting failed
/// known cross-store transfers unless `preview_only` is `true` (destination nodes can commit
/// before a later blob-copy error or timeout). Unknown-tool failures pass `known_door = None`.
pub fn cross_store_read_source_for_outcome(
    ctx: &Context,
    tool_name: &str,
    known_door: Option<DoorClass>,
    args: &Value,
    ok: bool,
) -> Option<String> {
    let door = if ok {
        known_door.unwrap_or(DoorClass::TwoWay)
    } else if is_cross_store_transfer_tool(tool_name)
        && args.get("preview_only").and_then(Value::as_bool) != Some(true)
    {
        known_door?
    } else {
        return None;
    };
    cross_store_read_source(ctx, tool_name, door, args)
}

/// Builds a `policy.taint` JSON value recording turn-scoped `cross_store_read: true` without ever
/// setting `tainted: true` unless `full_tainted` or `existing` already carries full taint.
pub fn merge_cross_store_read_taint(
    existing: Option<&Value>,
    source: &str,
    turn: u64,
    full_tainted: bool,
) -> Value {
    let was_tainted = full_tainted || existing.is_some_and(taint_value_is_full);
    let mut obj = match existing.and_then(Value::as_object) {
        Some(m) => m.clone(),
        None => serde_json::Map::new(),
    };
    if was_tainted {
        obj.insert("tainted".into(), Value::Bool(true));
    } else {
        obj.remove("tainted");
    }
    obj.insert("cross_store_read".into(), Value::Bool(true));
    obj.insert("source".into(), Value::String(source.to_string()));
    obj.insert("turn".into(), json!(turn));
    Value::Object(obj)
}

/// Extracts the active cross-store read taint source from a `policy.taint` value, ignoring entries
/// stamped on an earlier turn.
pub fn cross_store_read_source_from_value(
    val: Option<&Value>,
    active_turn: Option<u64>,
    state_turns: u64,
) -> Option<String> {
    let v = val?;
    if v.get("cross_store_read").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    if let Some(recorded_turn) = v.get("turn").and_then(Value::as_u64) {
        let cur_turn = active_turn
            .or_else(current_tool_call_turn)
            .unwrap_or_else(|| state_turns.saturating_add(1));
        if recorded_turn > 0 && recorded_turn < cur_turn {
            return None;
        }
    }
    Some(
        v.get("source")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("shared_store")
            .to_string(),
    )
}

/// Formats the canonical denial reason for an unconfirmed `DoorClass::OneWay` call after a
/// cross-store read.
pub fn cross_store_read_one_way_reason(tool_name: &str, source: &str) -> String {
    format!(
        "permission denied: cross-store read ('{source}') requires explicit owner confirmation before one-way tool '{}'",
        safe_tool_label(tool_name)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn as_map(v: Value) -> BTreeMap<String, Value> {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn personal_and_unscoped_classification_boundaries() {
        for raw in [
            json!({}),
            json!({ "stores": null, "turn_store": null }),
            json!({ "stores": {} }),
        ] {
            let t = classify_turn_store_trust(&as_map(raw.clone()));
            assert_eq!(
                t,
                TurnStoreTrust::Personal { origin_alias: None, origin_primary: true },
                "{raw}"
            );
            assert!(!t.is_shared() && !t.is_host_clamped());
            assert!(t.is_origin_primary() && t.is_personal_primary());
        }

        // Personal remote primary is never clamped solely on origin_remote or provenance.
        let remote_personal = classify_turn_store_trust(&as_map(json!({
            "stores": {
                "personal": {
                    "primary": true,
                    "remote": true,
                    "profile": " personal ",
                    "store_uid": " uid-1 "
                },
                "team": { "primary": false, "profile": "shared" }
            },
            "turn_store": {
                "origin_alias": "personal",
                "origin_profile": " personal ",
                "origin_uid": "uid-1",
                "origin_remote": true,
                "acl_hash": "any:string",
                "allowed_read": ["personal", "team"],
                "allowed_write": ["personal"],
                "initiating_principal": "agent:other",
                "provenance": "request",
                "partition_key": null,
                "extra_ignored": 123
            }
        })));
        assert_eq!(
            remote_personal,
            TurnStoreTrust::Personal { origin_alias: Some("personal".into()), origin_primary: true }
        );

        // Stamped personal turn without stores map stays Personal primary.
        assert_eq!(
            classify_turn_store_trust(&as_map(json!({
                "turn_store": { "origin_alias": "home", "origin_profile": "personal" }
            }))),
            TurnStoreTrust::Personal { origin_alias: Some("home".into()), origin_primary: true }
        );

        // Unscoped local primary defaults to Personal; explicit personal remote stays Personal.
        for stores in [
            json!({ "personal": { "primary": true } }),
            json!({ "personal": { "primary": true, "profile": null, "remote": false } }),
            json!({ "personal": { "primary": true, "remote": true, "profile": "personal" } }),
            json!({ "alpha": {} }),
        ] {
            let t = classify_turn_store_trust(&as_map(json!({ "stores": stores })));
            assert!(t.is_personal_primary(), "{stores} -> {t:?}");
        }

        // Non-primary Personal predicate check.
        let non_pri = TurnStoreTrust::Personal { origin_alias: Some("p".into()), origin_primary: false };
        assert!(!non_pri.is_personal_primary() && !non_pri.is_origin_primary() && !non_pri.is_shared());
    }

    #[test]
    fn shared_approved_unapproved_and_origin_primary_semantics() {
        // Explicit primary: false outside primary slot -> origin_primary: false.
        let sec_unapproved = classify_turn_store_trust(&as_map(json!({
            "stores": {
                "personal": { "primary": true, "profile": "personal" },
                "team-a": { "primary": false, "profile": "shared" }
            },
            "turn_store": { "origin_alias": "team-a", "origin_profile": "personal" }
        })));
        assert_eq!(
            sec_unapproved,
            TurnStoreTrust::Shared {
                origin_alias: "team-a".into(),
                origin_primary: false,
                host_execution_allowed: false,
            }
        );
        assert!(sec_unapproved.is_shared() && sec_unapproved.is_host_clamped());
        assert!(!sec_unapproved.is_origin_primary() && !sec_unapproved.is_personal_primary());

        // Secondary personal-profiled store with primary: false is still classified Shared.
        let sec_personal = classify_turn_store_trust(&as_map(json!({
            "stores": {
                "personal": { "primary": true, "profile": "personal" },
                "sec": { "primary": false, "profile": "personal" }
            },
            "turn_store": { "origin_alias": "sec", "origin_profile": "personal" }
        })));
        assert_eq!(
            sec_personal,
            TurnStoreTrust::Shared {
                origin_alias: "sec".into(),
                origin_primary: false,
                host_execution_allowed: false,
            }
        );

        // Secondary omitting explicit primary: false keeps origin_primary: true fail-closed.
        let sec_omitted = classify_turn_store_trust(&as_map(json!({
            "stores": {
                "personal": { "primary": true, "profile": "personal" },
                "team-a": { "profile": "shared" }
            },
            "turn_store": { "origin_alias": "team-a", "origin_profile": "shared" }
        })));
        assert_eq!(
            sec_omitted,
            TurnStoreTrust::Shared {
                origin_alias: "team-a".into(),
                origin_primary: true,
                host_execution_allowed: false,
            }
        );

        // Sole entry in primary slot with primary: false keeps origin_primary: true.
        let sole_false = classify_turn_store_trust(&as_map(json!({
            "stores": { "team-a": { "primary": false, "profile": "personal" } },
            "turn_store": { "origin_alias": "team-a", "origin_profile": "personal" }
        })));
        assert_eq!(
            sole_false,
            TurnStoreTrust::Shared {
                origin_alias: "team-a".into(),
                origin_primary: true,
                host_execution_allowed: false,
            }
        );

        // Shared turn without stores map keeps origin_primary: true fail-closed.
        let no_stores = classify_turn_store_trust(&as_map(json!({
            "turn_store": { "origin_alias": "team-a", "origin_profile": "shared" }
        })));
        assert_eq!(
            no_stores,
            TurnStoreTrust::Shared {
                origin_alias: "team-a".into(),
                origin_primary: true,
                host_execution_allowed: false,
            }
        );

        // Host profile=shared overrides spoofed scope origin_profile=personal; shared_execution=true
        // unlocks host execution while keeping is_shared() = true; non-bool "true" does not unlock.
        let approved = classify_turn_store_trust(&as_map(json!({
            "stores": { "team-a": { "primary": true, "profile": "shared", "shared_execution": true } },
            "turn_store": { "origin_alias": "team-a", "origin_profile": "personal" }
        })));
        assert_eq!(
            approved,
            TurnStoreTrust::Shared {
                origin_alias: "team-a".into(),
                origin_primary: true,
                host_execution_allowed: true,
            }
        );
        assert!(approved.is_shared() && !approved.is_host_clamped() && !approved.is_personal_primary());

        let str_exec = classify_turn_store_trust(&as_map(json!({
            "stores": { "team-a": { "primary": true, "profile": "shared", "shared_execution": "true" } },
            "turn_store": { "origin_alias": "team-a", "origin_profile": "shared" }
        })));
        assert!(str_exec.is_host_clamped());

        // Unscoped shared cases: remote primary without profile, explicit shared, primary: false.
        for (stores, expected_allowed) in [
            (json!({ "team": { "primary": true, "remote": true } }), false),
            (json!({ "team": { "primary": true, "profile": "shared", "shared_execution": true } }), true),
            (json!({ "team": { "primary": false, "profile": "personal" } }), false),
        ] {
            assert_eq!(
                classify_turn_store_trust(&as_map(json!({ "stores": stores }))),
                TurnStoreTrust::Shared {
                    origin_alias: "team".into(),
                    origin_primary: true,
                    host_execution_allowed: expected_allowed,
                },
                "{stores}"
            );
        }
    }

    #[test]
    fn malformed_inputs_and_uid_mismatch_fail_closed_even_with_approval() {
        let receipt = json!({
            "store_alias": "team-a",
            "verified": true,
            "receipt": "rcpt-1"
        });
        let cases = [
            ("stores non-object", json!({ "stores": 42 }), "malformed trusted stores map"),
            ("stores array", json!({ "stores": [] }), "malformed trusted stores map"),
            ("turn_store string", json!({ "turn_store": "bad" }), "malformed trusted turn_store scope"),
            (
                "origin_alias null",
                json!({ "turn_store": { "origin_alias": null, "origin_profile": "personal" } }),
                "malformed trusted turn_store scope",
            ),
            (
                "origin_profile null",
                json!({ "turn_store": { "origin_alias": "team-a", "origin_profile": null } }),
                "malformed trusted turn_store scope",
            ),
            (
                "origin_profile int",
                json!({ "turn_store": { "origin_alias": "team-a", "origin_profile": 99 } }),
                "malformed trusted turn_store scope",
            ),
            (
                "acl_hash null",
                json!({ "turn_store": { "origin_alias": "team-a", "origin_profile": "personal", "acl_hash": null } }),
                "malformed trusted turn_store scope",
            ),
            (
                "origin_uid int",
                json!({ "turn_store": { "origin_alias": "team-a", "origin_profile": "personal", "origin_uid": 7 } }),
                "malformed trusted turn_store scope",
            ),
            (
                "origin_remote str",
                json!({ "turn_store": { "origin_alias": "team-a", "origin_profile": "personal", "origin_remote": "true" } }),
                "malformed trusted turn_store scope",
            ),
            (
                "allowed_read non-str elem",
                json!({ "turn_store": { "origin_alias": "team-a", "origin_profile": "personal", "allowed_read": [1] } }),
                "malformed trusted turn_store scope",
            ),
            (
                "allowed_write null",
                json!({ "turn_store": { "origin_alias": "team-a", "origin_profile": "personal", "allowed_write": null } }),
                "malformed trusted turn_store scope",
            ),
            (
                "initiating_principal bool",
                json!({ "turn_store": { "origin_alias": "team-a", "origin_profile": "personal", "initiating_principal": true } }),
                "malformed trusted turn_store scope",
            ),
            (
                "provenance array",
                json!({ "turn_store": { "origin_alias": "team-a", "origin_profile": "personal", "provenance": [] } }),
                "malformed trusted turn_store scope",
            ),
            (
                "partition_key int",
                json!({ "turn_store": { "origin_alias": "team-a", "origin_profile": "personal", "partition_key": 99 } }),
                "malformed trusted turn_store scope",
            ),
            (
                "missing origin_alias",
                json!({ "turn_store": { "origin_profile": "personal" } }),
                "missing or invalid turn_store.origin_alias",
            ),
            (
                "untrimmed origin_alias",
                json!({ "turn_store": { "origin_alias": " team-a ", "origin_profile": "personal" } }),
                "missing or invalid turn_store.origin_alias",
            ),
            (
                "traversal origin_alias",
                json!({ "turn_store": { "origin_alias": "../evil", "origin_profile": "personal" } }),
                "missing or invalid turn_store.origin_alias",
            ),
            (
                "missing origin_profile",
                json!({ "turn_store": { "origin_alias": "team-a" } }),
                "missing or invalid turn_store.origin_profile",
            ),
            (
                "empty origin_profile",
                json!({ "turn_store": { "origin_alias": "team-a", "origin_profile": "  " } }),
                "missing or invalid turn_store.origin_profile",
            ),
            (
                "unknown origin_profile",
                json!({ "turn_store": { "origin_alias": "team-a", "origin_profile": "public" } }),
                "missing or invalid turn_store.origin_profile",
            ),
            (
                "empty stores with stamped turn",
                json!({
                    "stores": {},
                    "turn_store": { "origin_alias": "team-a", "origin_profile": "personal" }
                }),
                "unknown turn_store.origin_alias",
            ),
            (
                "entry non-object",
                json!({
                    "stores": { "team-a": "bad" },
                    "turn_store": { "origin_alias": "team-a", "origin_profile": "shared" }
                }),
                "malformed trusted store entry",
            ),
            (
                "entry primary non-bool",
                json!({
                    "stores": { "team-a": { "primary": "yes", "shared_execution": true } },
                    "turn_store": { "origin_alias": "team-a", "origin_profile": "shared" }
                }),
                "malformed trusted store entry",
            ),
            (
                "entry remote non-bool",
                json!({
                    "stores": { "team-a": { "remote": 1, "shared_execution": true } },
                    "turn_store": { "origin_alias": "team-a", "origin_profile": "shared" }
                }),
                "malformed trusted store entry",
            ),
            (
                "entry invalid profile",
                json!({
                    "stores": { "team-a": { "profile": "guest", "shared_execution": true } },
                    "turn_store": { "origin_alias": "team-a", "origin_profile": "shared" }
                }),
                "invalid profile in trusted stores",
            ),
            (
                "entry malformed profile",
                json!({
                    "stores": { "team-a": { "profile": false, "shared_execution": true } },
                    "turn_store": { "origin_alias": "team-a", "origin_profile": "shared" }
                }),
                "malformed profile in trusted stores",
            ),
            (
                "entry malformed store_uid",
                json!({
                    "stores": { "team-a": { "store_uid": 123, "shared_execution": true } },
                    "turn_store": { "origin_alias": "team-a", "origin_profile": "shared" }
                }),
                "malformed store_uid in trusted stores",
            ),
            (
                "origin_uid mismatch",
                json!({
                    "stores": { "team-a": { "primary": true, "profile": "shared", "store_uid": "uid-host", "shared_execution": true } },
                    "turn_store": { "origin_alias": "team-a", "origin_profile": "shared", "origin_uid": "uid-scope" }
                }),
                "turn_store.origin_uid mismatches trusted store_uid",
            ),
            (
                "unscoped bad alias",
                json!({ "stores": { "bad/alias": { "primary": true, "profile": "personal" } } }),
                "invalid primary alias in trusted stores",
            ),
            (
                "unscoped entry non-object",
                json!({ "stores": { "team-a": null } }),
                "malformed primary entry in trusted stores",
            ),
            (
                "unscoped primary non-bool",
                json!({ "stores": { "team-a": { "primary": "true" } } }),
                "malformed primary entry in trusted stores",
            ),
            (
                "unscoped remote non-bool",
                json!({ "stores": { "team-a": { "remote": "false" } } }),
                "malformed primary entry in trusted stores",
            ),
            (
                "unscoped bad profile",
                json!({ "stores": { "team-a": { "profile": "unknown" } } }),
                "invalid profile in trusted stores",
            ),
            (
                "unscoped bad store_uid",
                json!({ "stores": { "team-a": { "store_uid": [] } } }),
                "malformed store_uid in trusted stores",
            ),
        ];

        for (name, raw, expected_reason) in cases {
            let mut map = as_map(raw);
            map.insert(TRUSTED_SHARED_EXECUTION_APPROVAL.into(), receipt.clone());
            let t = classify_turn_store_trust(&map);
            assert_eq!(t, TurnStoreTrust::Malformed { reason: expected_reason }, "{name}");
            assert!(t.is_shared() && t.is_host_clamped());
            assert!(!t.is_origin_primary() && !t.is_personal_primary());
        }
    }

    #[test]
    fn shared_execution_approval_and_expiry_boundaries() {
        let now = 1_700_000_000_000_i64;
        let base = |approval: Value| {
            as_map(json!({
                "stores": {
                    "team-a": { "primary": true, "profile": "shared", "store_uid": "uid-2" }
                },
                "turn_store": { "origin_alias": "team-a", "origin_profile": "shared" },
                "shared_execution_approval": approval
            }))
        };

        for (name, approval, clock, expect_allowed) in [
            ("non-object bool", json!(true), Some(now), false),
            ("unverified", json!({ "store_alias": "team-a", "verified": false, "receipt": "r1" }), Some(now), false),
            ("verified string", json!({ "store_alias": "team-a", "verified": "true", "receipt": "r1" }), Some(now), false),
            ("wrong alias", json!({ "store_alias": "other", "verified": true, "receipt": "r1" }), Some(now), false),
            ("missing receipt", json!({ "store_alias": "team-a", "verified": true }), Some(now), false),
            ("blank receipt", json!({ "store_alias": "team-a", "verified": true, "receipt": "   " }), Some(now), false),
            ("empty uid", json!({ "store_alias": "team-a", "verified": true, "receipt": "r1", "store_uid": "  " }), Some(now), false),
            ("non-string uid", json!({ "store_alias": "team-a", "verified": true, "receipt": "r1", "store_uid": 2 }), Some(now), false),
            ("mismatched uid", json!({ "store_alias": "team-a", "verified": true, "receipt": "r1", "store_uid": "uid-9" }), Some(now), false),
            ("expired before now", json!({ "store_alias": "team-a", "verified": true, "receipt": "r1", "expires_at_ms": now - 1 }), Some(now), false),
            ("expired at exact now", json!({ "store_alias": "team-a", "verified": true, "receipt": "r1", "expires_at_ms": now }), Some(now), false),
            ("clock unavailable", json!({ "store_alias": "team-a", "verified": true, "receipt": "r1", "expires_at_ms": now + 1000 }), None, false),
            ("float expiry", json!({ "store_alias": "team-a", "verified": true, "receipt": "r1", "expires_at_ms": 1.5 }), Some(now), false),
            ("u64 overflow expiry", json!({ "store_alias": "team-a", "verified": true, "receipt": "r1", "expires_at_ms": u64::MAX }), Some(now), false),
            ("string expiry", json!({ "store_alias": "team-a", "verified": true, "receipt": "r1", "expires_at_ms": "9999999999999" }), Some(now), false),
            ("valid no expiry", json!({ "store_alias": "team-a", "verified": true, "receipt": "r1" }), None, true),
            ("valid null expiry & uid", json!({ "store_alias": "team-a", "verified": true, "receipt": "r1", "store_uid": null, "expires_at_ms": null }), Some(now), true),
            ("valid trimmed uid", json!({ "store_alias": "team-a", "verified": true, "receipt": "r1", "store_uid": " uid-2 " }), Some(now), true),
            ("valid at now + 1", json!({ "store_alias": "team-a", "verified": true, "receipt": "r1", "expires_at_ms": now + 1 }), Some(now), true),
        ] {
            let t = classify_turn_store_trust_at(&base(approval), clock);
            assert_eq!(
                t,
                TurnStoreTrust::Shared {
                    origin_alias: "team-a".into(),
                    origin_primary: true,
                    host_execution_allowed: expect_allowed,
                },
                "{name}"
            );
        }

        // Receipt requiring store_uid fails closed when neither host nor scope carries a UID,
        // and succeeds when scope carries the matching UID.
        let no_uid = as_map(json!({
            "stores": { "team-a": { "primary": true, "profile": "shared", "store_uid": "  " } },
            "turn_store": { "origin_alias": "team-a", "origin_profile": "shared" },
            "shared_execution_approval": {
                "store_alias": "team-a",
                "store_uid": "uid-2",
                "verified": true,
                "receipt": "r1"
            }
        }));
        assert!(classify_turn_store_trust_at(&no_uid, Some(now)).is_host_clamped());

        let scope_uid = as_map(json!({
            "stores": { "team-a": { "primary": true, "profile": "shared" } },
            "turn_store": { "origin_alias": "team-a", "origin_profile": "shared", "origin_uid": "uid-2" },
            "shared_execution_approval": {
                "store_alias": "team-a",
                "store_uid": "uid-2",
                "verified": true,
                "receipt": "r1"
            }
        }));
        assert!(!classify_turn_store_trust_at(&scope_uid, Some(now)).is_host_clamped());

        // Unscoped shared primary also honors a matching approval receipt.
        let unscoped_approved = as_map(json!({
            "stores": { "team-a": { "primary": true, "profile": "shared", "store_uid": "uid-2" } },
            "shared_execution_approval": {
                "store_alias": "team-a",
                "store_uid": "uid-2",
                "verified": true,
                "receipt": "r1",
                "expires_at_ms": now + 10
            }
        }));
        assert!(!classify_turn_store_trust_at(&unscoped_approved, Some(now)).is_host_clamped());

        // Wall-clock wrapper rejects clearly past expiry and skips clock when no expiry is set.
        let past = base(json!({ "store_alias": "team-a", "verified": true, "receipt": "r1", "expires_at_ms": 1 }));
        assert!(classify_turn_store_trust(&past).is_host_clamped());
        let no_exp = base(json!({ "store_alias": "team-a", "verified": true, "receipt": "r1" }));
        let mut clock_called = false;
        let t = classify_turn_store_trust_with_clock(&no_exp, || {
            clock_called = true;
            Some(now)
        });
        assert!(!t.is_host_clamped() && !clock_called);
    }
}
