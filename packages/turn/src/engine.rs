//! Turn loop driver (`drive_turn_loop`, `step_ev`, `finish_turn`) and `PluginTurnDriver`.

use crate::config::{
    build_turn_error_payload, summarize_turn_error, TurnConfig, TurnErrorInfo,
    DEFAULT_ERROR_MAX_CHARS, MAX_STEP_DECISION_RETRIES, TURN_DONE_EVENT, TURN_ERROR_EVENT,
    TURN_START_EVENT, TURN_STATE_KEY,
};
use crate::contract;
use crate::durable_journal::{DurableTurnSlot, TurnPhase};
use crate::policy::{self, TurnErrorGuardState, TurnRetry, TURN_ERROR_GUARD_KEY};
use crate::step::{
    emit_repaired_tool_traces, emit_tr, emit_tr_uncancelled, enter_park, match_wake_event,
    read_compaction_count, repair_unmatched_tool_calls_collect, reset_step_queue, resume_park,
    sleep_preemptible, step_model, step_tools, ParkedResume, TurnCursor, TurnOutcome,
};
use impromptu_core::agent::models_wire::{BillingScope, QuotaScope};
use impromptu_core::state::is_human_principal;
use impromptu_core::{
    has_pending_event, matches_event_pattern, shutdown_sources, state_get, Context, Event,
    EventQueue, Output, PreemptReason, Preempted, RefFut, RunDriver, TraceRecord,
};
use crate::{
    classify_turn_store_trust, filter_shared_turn_tool_names, install_host_hooks,
    output_to_tool_text, ContextToolExt, ContextTurnExt, EventPartsExt, Message, StepDecision,
    TrustedConfig,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const TRUSTED_TURN_STORE_KEY: &str = "turn_store";
const TRUSTED_STORES_KEY: &str = "stores";
const META_WAKE_ORIGIN_KEY: &str = "wake_origin";
const MAX_STORE_RR_ALIASES: usize = 64;

fn clear_turn_store(ctx: &mut Context) {
    let _ = TrustedConfig::take_pending_trace_turn_store(ctx);
    if ctx.trusted().contains_key(TRUSTED_TURN_STORE_KEY) {
        ctx.remove_trusted(TRUSTED_TURN_STORE_KEY);
    }
    TrustedConfig::restore_primary_partition(ctx);
}

/// Unconditionally clears `ctx.trusted()["turn_store"]` and restores the primary `TurnState`
/// partition when the turn loop exits, including on panic unwind or mid-turn future drop.
struct TurnStoreClearGuard<'a>(&'a mut Context);

impl Drop for TurnStoreClearGuard<'_> {
    fn drop(&mut self) {
        clear_turn_store(self.0);
    }
}

/// Temporarily clears `ctx.trusted()["turn_store"]` and swaps `TurnState` back to the primary
/// partition while dispatching a cross-store primary non-turn control event, restoring the active
/// turn's scope and partition on exit (including unwind/drop, after which the outer
/// [`TurnStoreClearGuard`] still clears and restores primary on loop exit).
struct TurnStoreSuspendGuard<'a> {
    ctx: &'a mut Context,
    saved: Option<Value>,
    saved_pending: Option<Value>,
    suspended_partition: bool,
}

impl<'a> TurnStoreSuspendGuard<'a> {
    fn new(ctx: &'a mut Context) -> Self {
        let saved = ctx.remove_trusted(TRUSTED_TURN_STORE_KEY);
        let saved_pending = TrustedConfig::take_pending_trace_turn_store(ctx);
        let suspended_partition = TrustedConfig::suspend_to_primary_partition(ctx);
        Self { ctx, saved, saved_pending, suspended_partition }
    }
}

impl Drop for TurnStoreSuspendGuard<'_> {
    fn drop(&mut self) {
        if self.suspended_partition {
            self.suspended_partition = false;
            TrustedConfig::resume_suspended_partition(self.ctx);
        } else {
            TrustedConfig::restore_primary_partition(self.ctx);
        }
        match self.saved_pending.take() {
            Some(prev) => TrustedConfig::set_pending_trace_turn_store(self.ctx, prev),
            None => {
                let _ = TrustedConfig::take_pending_trace_turn_store(self.ctx);
            }
        }
        match self.saved.take() {
            Some(prev) => {
                self.ctx.set_trusted(TRUSTED_TURN_STORE_KEY, prev);
            }
            None => {
                if self.ctx.trusted().contains_key(TRUSTED_TURN_STORE_KEY) {
                    self.ctx.remove_trusted(TRUSTED_TURN_STORE_KEY);
                }
            }
        }
    }
}

struct TurnBase<'a> {
    prompt: &'a str,
    shared_prompt: &'a str,
    tools: &'a [Value],
    shared_tools: &'a [Value],
}

struct PrimaryStoreInfo {
    alias: String,
    all_aliases: Vec<String>,
    remote: bool,
    personal: bool,
    read_only: bool,
    uid: String,
}

fn entry_is_read_only(entry: &Value) -> bool {
    match entry.get("mode") {
        None | Some(Value::Null) => false,
        Some(Value::String(m)) if m.eq_ignore_ascii_case("rw") => false,
        Some(_) => true,
    }
}

fn entry_is_personal(entry: &Value, host_primary: bool, origin_remote: bool) -> bool {
    if !host_primary {
        return false;
    }
    match entry.get("profile") {
        None | Some(Value::Null) => !origin_remote,
        Some(Value::String(p)) => p.trim() == "personal",
        Some(_) => false,
    }
}

fn wo_profile_forces_shared(wo: &serde_json::Map<String, Value>) -> bool {
    match wo.get("origin_profile") {
        None | Some(Value::Null) => false,
        Some(Value::String(p)) => p.trim() != "personal",
        Some(_) => true,
    }
}

fn primary_store_info(ctx: &Context) -> Option<PrimaryStoreInfo> {
    let trusted = ctx.trusted();
    let stores = trusted.get(TRUSTED_STORES_KEY)?.as_object()?;
    if stores.is_empty() {
        return None;
    }
    let all_aliases: Vec<String> = stores.keys().cloned().collect();
    let (alias, entry) = stores
        .iter()
        .find(|(_, v)| v.get("primary").and_then(Value::as_bool) == Some(true))
        .or_else(|| stores.iter().next())?;
    let host_primary = entry.get("primary").and_then(Value::as_bool).unwrap_or(true);
    let remote = entry.get("remote").and_then(Value::as_bool).unwrap_or(false);
    let personal = entry_is_personal(entry, host_primary, remote);
    let read_only = entry_is_read_only(entry);
    let uid = entry
        .get("store_uid")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    Some(PrimaryStoreInfo {
        alias: alias.clone(),
        all_aliases,
        remote,
        personal,
        read_only,
        uid,
    })
}

fn fail_closed_turn_store_scope(origin_alias: &str) -> Value {
    json!({
        "origin_alias": origin_alias,
        "origin_uid": "",
        "origin_profile": "shared",
        "origin_remote": true,
        "acl_hash": "",
        "allowed_read": [],
        "allowed_write": [],
        "initiating_principal": "",
        "provenance": "untrusted_data",
    })
}

fn has_wake_origin_meta(ev: &Event) -> bool {
    ev.meta.get(META_WAKE_ORIGIN_KEY).is_some_and(|v| !v.is_null())
}

fn wake_origin_alias(ev: &Event) -> Option<&str> {
    ev.meta
        .get(META_WAKE_ORIGIN_KEY)
        .and_then(|w| w.get("store_alias"))
        .and_then(Value::as_str)
        .filter(|s| TrustedConfig::is_valid_store_alias(s))
}

fn normalized_acl_field(v: Option<&Value>) -> Option<String> {
    match v {
        None | Some(Value::Null) => Some(TrustedConfig::DEFAULT_ACL_HASH.to_string()),
        Some(Value::String(s)) => TrustedConfig::normalize_acl_hash(s).ok(),
        Some(_) => None,
    }
}

fn sanitize_shutdown_for_trace(ctx: &Context, ev: &Event) -> Event {
    let trusted = ctx.trusted();
    let Some(raw_ts) = trusted.get(TRUSTED_TURN_STORE_KEY).filter(|v| !v.is_null()) else {
        return ev.clone();
    };
    let active_alias = raw_ts.get("origin_alias").and_then(Value::as_str).filter(|s| !s.is_empty());
    let is_default_personal = matches!(TrustedConfig::non_default_turn_partition(&trusted), Ok(None));
    let ev_store = ev
        .payload
        .get("store")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let same_store = if has_wake_origin_meta(ev) {
        steer_matches_active_turn(ctx, ev) && ev_store.is_none_or(|s| Some(s) == active_alias)
    } else if let Some(s) = ev_store {
        is_default_personal && Some(s) == active_alias
    } else {
        is_default_personal
    };
    if same_store {
        return ev.clone();
    }
    let force = ev.payload["force"] == true;
    Event::new("shutdown", json!({"force": force})).with_priority(ev.priority)
}

fn overlay_turn_store_quota(scope: &mut Value, entry: Option<&Value>, is_personal: bool) {
    let Some(obj) = entry.and_then(Value::as_object) else {
        return;
    };
    let mut any = false;
    if let Some(raw) = obj.get("quota_scope").filter(|v| !v.is_null()) {
        let qs = raw
            .as_str()
            .and_then(|s| QuotaScope::parse(s).ok())
            .unwrap_or(QuotaScope::TeamOrDeny);
        scope["quota_scope"] = json!(qs.as_str());
        any = true;
    }
    let has_team_key = obj
        .get("has_team_key")
        .filter(|v| !v.is_null())
        .map(|v| v.as_bool().unwrap_or(false));
    if let Some(htk) = has_team_key {
        scope["has_team_key"] = json!(htk);
        any = true;
    }
    let is_team_runner =
        !is_personal && obj.get("is_team_runner").and_then(Value::as_bool) == Some(true);
    if is_team_runner {
        scope["is_team_runner"] = json!(true);
        any = true;
    }
    if let Some(cp) = obj
        .get("controller_principal")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty() && !t.chars().any(char::is_whitespace) && is_human_principal(t))
    {
        scope["controller_principal"] = json!(cp);
        any = true;
    }
    if any {
        let billing = if !is_personal && (has_team_key == Some(true) || is_team_runner) {
            BillingScope::Team
        } else {
            BillingScope::Personal
        };
        scope["billing_scope"] = json!(billing.as_str());
    }
}

fn build_turn_store_scope(ctx: &Context, ev: &Event) -> Option<(Option<String>, Value)> {
    let trusted = ctx.trusted();
    let stores = trusted.get(TRUSTED_STORES_KEY).and_then(Value::as_object);
    let primary_info = primary_store_info(ctx);

    if let Some(raw_wo) = ev.meta.get(META_WAKE_ORIGIN_KEY).filter(|v| !v.is_null()) {
        if trusted.get(TRUSTED_STORES_KEY).is_some_and(|v| !v.is_null() && !v.is_object()) {
            return Some((None, fail_closed_turn_store_scope("")));
        }
        let Some(wo) = raw_wo.as_object() else {
            return Some((None, fail_closed_turn_store_scope("")));
        };
        let Some(origin_alias) = wo
            .get("store_alias")
            .and_then(Value::as_str)
            .filter(|s| TrustedConfig::is_valid_store_alias(s))
        else {
            return Some((None, fail_closed_turn_store_scope("")));
        };
        let raw_acl = match wo.get("acl_hash") {
            None | Some(Value::Null) => "",
            Some(Value::String(s)) if TrustedConfig::normalize_acl_hash(s).is_ok() => s.as_str(),
            Some(_) => return Some((None, fail_closed_turn_store_scope(""))),
        };
        let wo_remote = wo.get("origin_remote").and_then(Value::as_bool).unwrap_or(false);
        let wo_uid = wo.get("store_uid").and_then(Value::as_str).map(str::trim).unwrap_or("");
        let (host_personal, origin_remote, read_only, origin_uid) = if let Some(map) = stores {
            let Some(entry) = map.get(origin_alias) else {
                return Some((
                    Some(origin_alias.to_string()),
                    fail_closed_turn_store_scope(origin_alias),
                ));
            };
            let pri_alias = primary_info.as_ref().map(|p| p.alias.as_str());
            let host_primary = entry
                .get("primary")
                .and_then(Value::as_bool)
                .unwrap_or(pri_alias == Some(origin_alias));
            let host_remote = entry.get("remote").and_then(Value::as_bool).unwrap_or(false);
            let origin_remote = host_remote || wo_remote;
            let host_personal = entry_is_personal(entry, host_primary, origin_remote);
            let host_uid = entry
                .get("store_uid")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(wo_uid);
            (host_personal, origin_remote, entry_is_read_only(entry), host_uid.to_string())
        } else {
            let wo_primary = wo.get("primary").and_then(Value::as_bool).unwrap_or(false);
            (wo_primary && !wo_remote, wo_remote, false, wo_uid.to_string())
        };
        let is_personal_turn = host_personal && !wo_profile_forces_shared(wo);
        let origin_profile = if is_personal_turn { "personal" } else { "shared" };
        let raw_prov = match wo.get("provenance") {
            None | Some(Value::Null) => "request",
            Some(Value::String(s)) => match s.trim() {
                "directive" => "directive",
                "request" => "request",
                _ => "untrusted_data",
            },
            Some(_) => "untrusted_data",
        };
        let provenance = if !is_personal_turn && raw_prov == "directive" {
            "request"
        } else {
            raw_prov
        };
        let allowed_read = match primary_info.as_ref() {
            Some(info) if is_personal_turn && provenance == "directive" => {
                let mut list = vec![origin_alias.to_string()];
                for a in &info.all_aliases {
                    if a != origin_alias {
                        list.push(a.clone());
                    }
                }
                list
            }
            _ => vec![origin_alias.to_string()],
        };
        let allowed_write = if read_only { Vec::new() } else { vec![origin_alias.to_string()] };
        let mut scope = json!({
            "origin_alias": origin_alias,
            "origin_uid": origin_uid,
            "origin_profile": origin_profile,
            "origin_remote": origin_remote,
            "acl_hash": raw_acl,
            "allowed_read": allowed_read,
            "allowed_write": allowed_write,
            "initiating_principal": wo.get("initiating_principal").and_then(Value::as_str).unwrap_or(""),
            "provenance": provenance,
        });
        if let Some(pk) =
            wo.get("partition_key").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
        {
            scope["partition_key"] = json!(pk);
        }
        overlay_turn_store_quota(
            &mut scope,
            stores.and_then(|m| m.get(origin_alias)),
            is_personal_turn,
        );
        return Some((Some(origin_alias.to_string()), scope));
    }

    // Interactive CLI/REPL or unstamped turn without `WakeOrigin`: keep a single-store personal
    // primary unscoped, but install `turn_store` for multi-store or single-store shared contexts.
    let pri = primary_info?;
    if pri.all_aliases.len() <= 1 && pri.personal {
        return None;
    }
    if !TrustedConfig::is_valid_store_alias(&pri.alias) {
        return Some((None, fail_closed_turn_store_scope("")));
    }
    let mut allowed_read = vec![pri.alias.clone()];
    if pri.personal {
        for a in &pri.all_aliases {
            if a != &pri.alias {
                allowed_read.push(a.clone());
            }
        }
    }
    let allowed_write = if pri.read_only { Vec::new() } else { vec![pri.alias.clone()] };
    let mut scope = json!({
        "origin_alias": pri.alias,
        "origin_uid": pri.uid,
        "origin_profile": if pri.personal { "personal" } else { "shared" },
        "origin_remote": pri.remote,
        "acl_hash": "",
        "allowed_read": allowed_read,
        "allowed_write": allowed_write,
        "initiating_principal": "",
        "provenance": if pri.personal { "directive" } else { "request" },
    });
    overlay_turn_store_quota(&mut scope, stores.and_then(|m| m.get(&pri.alias)), pri.personal);
    Some((Some(pri.alias), scope))
}

fn steer_matches_active_turn(ctx: &Context, ev: &Event) -> bool {
    if has_wake_origin_meta(ev) && wake_origin_alias(ev).is_none() {
        return false;
    }
    let trusted = ctx.trusted();
    if trusted
        .get(TRUSTED_TURN_STORE_KEY)
        .is_some_and(|v| !v.is_null() && !v.is_object())
    {
        return false;
    }
    let active = trusted.get(TRUSTED_TURN_STORE_KEY).and_then(Value::as_object);
    let ev_wo = ev.meta.get(META_WAKE_ORIGIN_KEY).and_then(Value::as_object);
    fn non_empty(v: Option<&Value>) -> Option<&str> {
        v.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
    }
    match (active, ev_wo) {
        (Some(ts), Some(wo)) => {
            let ts_alias = non_empty(ts.get("origin_alias"));
            let wo_alias = wake_origin_alias(ev);
            let ts_part = non_empty(ts.get("partition_key"));
            let wo_part = non_empty(wo.get("partition_key"));
            let ts_acl = normalized_acl_field(ts.get("acl_hash"));
            let wo_acl = normalized_acl_field(wo.get("acl_hash"));
            ts_alias.is_some()
                && ts_alias == wo_alias
                && ts_part == wo_part
                && ts_acl.is_some()
                && ts_acl == wo_acl
        }
        (None, Some(wo)) => {
            if non_empty(wo.get("partition_key")).is_some()
                || normalized_acl_field(wo.get("acl_hash")).as_deref()
                    != Some(TrustedConfig::DEFAULT_ACL_HASH)
            {
                return false;
            }
            let Some(pri) = primary_store_info(ctx) else {
                return true;
            };
            wake_origin_alias(ev) == Some(pri.alias.as_str())
        }
        (Some(ts), None) => {
            // Unstamped steers never trust payload `store_alias` to enter a shared or partitioned
            // turn; in multi-store mode they may only steer an unpartitioned primary personal turn.
            let Some(ts_alias) = non_empty(ts.get("origin_alias")) else {
                return false;
            };
            if non_empty(ts.get("partition_key")).is_some()
                || normalized_acl_field(ts.get("acl_hash")).as_deref()
                    != Some(TrustedConfig::DEFAULT_ACL_HASH)
            {
                return false;
            }
            let payload_alias = non_empty(ev.payload.get("store_alias"));
            match primary_store_info(ctx) {
                Some(pri) if pri.all_aliases.len() > 1 => {
                    ts_alias == pri.alias
                        && ts.get("origin_profile").and_then(Value::as_str) == Some("personal")
                        && payload_alias.is_none()
                }
                Some(pri) => ts_alias == pri.alias && payload_alias.is_none_or(|sa| sa == ts_alias),
                None => payload_alias.is_none_or(|sa| sa == ts_alias),
            }
        }
        (None, None) => true,
    }
}

fn park_event_matches_active_turn(ctx: &Context, wake_on: &[String], ev: &Event) -> bool {
    if ev.kind == contract::TURN_STEER_EVENT {
        return steer_matches_active_turn(ctx, ev)
            && (ev.priority > 0 || match_wake_event(wake_on, ev).is_some());
    }
    match_wake_event(wake_on, ev).is_some()
        && (!has_wake_origin_meta(ev) || steer_matches_active_turn(ctx, ev))
}

fn is_schedulable_turn(ev: &Event) -> bool {
    !matches!(ev.kind.as_str(), "shutdown" | "interrupt") && triggers_turn(ev)
}

fn effective_turn_alias<'a>(ev: &'a Event, primary_alias: Option<&'a str>) -> &'a str {
    wake_origin_alias(ev).or(primary_alias).unwrap_or("")
}

struct WakeHostFlags {
    primary: bool,
    personal: bool,
}

fn wake_origin_host_flags(ctx: &Context, ev: &Event) -> Option<WakeHostFlags> {
    let wo = ev.meta.get(META_WAKE_ORIGIN_KEY)?.as_object()?;
    let alias = wake_origin_alias(ev)?;
    let wo_remote = wo.get("origin_remote").and_then(Value::as_bool).unwrap_or(false);
    let trusted = ctx.trusted();
    if let Some(raw_stores) = trusted.get(TRUSTED_STORES_KEY).filter(|v| !v.is_null()) {
        let map = raw_stores.as_object()?;
        let entry = map.get(alias)?;
        let pri_alias = primary_store_info(ctx).map(|p| p.alias);
        let host_pri = entry
            .get("primary")
            .and_then(Value::as_bool)
            .unwrap_or(pri_alias.as_deref() == Some(alias));
        let host_rem = entry.get("remote").and_then(Value::as_bool).unwrap_or(false);
        let origin_remote = host_rem || wo_remote;
        Some(WakeHostFlags {
            primary: host_pri,
            personal: entry_is_personal(entry, host_pri, origin_remote),
        })
    } else {
        let primary = wo.get("primary").and_then(Value::as_bool).unwrap_or(false);
        Some(WakeHostFlags { primary, personal: primary && !wo_remote })
    }
}

fn is_cross_store_event(ctx: &Context, ev: &Event) -> bool {
    has_wake_origin_meta(ev) && !steer_matches_active_turn(ctx, ev)
}

fn non_turn_allowed_mid_turn(ctx: &Context, ev: &Event) -> bool {
    if ev.kind == contract::TURN_STEER_EVENT {
        return steer_matches_active_turn(ctx, ev);
    }
    !is_cross_store_event(ctx, ev)
        || wake_origin_host_flags(ctx, ev).is_some_and(|flags| flags.primary)
}

fn interrupt_allowed_for_active_turn(ctx: &Context, ev: &Event) -> bool {
    if !has_wake_origin_meta(ev) {
        return true;
    }
    let Some(flags) = wake_origin_host_flags(ctx, ev) else {
        return false;
    };
    flags.primary || steer_matches_active_turn(ctx, ev)
}

fn purge_disallowed_interrupts(ctx: &Context, q: &EventQueue) {
    q.retain(|e| e.kind != "interrupt" || interrupt_allowed_for_active_turn(ctx, e));
}

fn is_urgent_personal_wake(ctx: &Context, ev: &Event) -> bool {
    let Some(wo) = ev.meta.get(META_WAKE_ORIGIN_KEY).and_then(Value::as_object) else {
        return false;
    };
    let Some(flags) = wake_origin_host_flags(ctx, ev) else {
        return false;
    };
    let is_directive = wo.get("provenance").and_then(Value::as_str).map(str::trim) == Some("directive");
    let urgent = wo.get("urgent").and_then(Value::as_bool).unwrap_or(false);
    flags.personal && !wo_profile_forces_shared(wo) && is_directive && urgent
}

fn record_served_alias(rr: &mut VecDeque<String>, alias: &str) {
    rr.retain(|a| a != alias);
    rr.push_back(alias.to_string());
    while rr.len() > MAX_STORE_RR_ALIASES {
        rr.pop_front();
    }
}

fn pop_before_shutdown(q: &EventQueue, pred: impl Fn(&Event) -> bool) -> Option<Event> {
    let saw_shutdown = std::cell::Cell::new(false);
    q.pop_where(|e| {
        if saw_shutdown.get() {
            return false;
        }
        if e.kind == "shutdown" {
            saw_shutdown.set(true);
            return false;
        }
        pred(e)
    })
}

fn pop_next_fair_turn_event(
    ctx: &Context,
    q: &EventQueue,
    rr: &mut VecDeque<String>,
) -> Option<Event> {
    purge_disallowed_interrupts(ctx, q);
    if q.has_pending(|e| {
        e.kind == "interrupt"
            || (e.kind == "shutdown" && (e.priority > 0 || e.payload["force"] == true))
    }) {
        return None;
    }
    let pri_alias = primary_store_info(ctx).map(|p| p.alias);
    let pri_ref = pri_alias.as_deref();
    let saw_shutdown = std::cell::Cell::new(false);
    let saw_stamped = std::cell::Cell::new(false);
    let first_alias = std::cell::RefCell::new(None::<String>);
    let saw_distinct = std::cell::Cell::new(false);
    let _ = q.has_pending(|e| {
        if saw_shutdown.get() {
            return false;
        }
        if e.kind == "shutdown" {
            saw_shutdown.set(true);
            return false;
        }
        if !is_schedulable_turn(e) {
            return false;
        }
        if wake_origin_alias(e).is_some() {
            saw_stamped.set(true);
        }
        let alias = effective_turn_alias(e, pri_ref);
        let mut slot = first_alias.borrow_mut();
        match slot.as_deref() {
            None => *slot = Some(alias.to_string()),
            Some(prev) if prev != alias => saw_distinct.set(true),
            Some(_) => {}
        }
        saw_stamped.get() && saw_distinct.get()
    });
    if !(saw_stamped.get() && saw_distinct.get()) {
        return None;
    }
    // Drain non-turn control events before selecting the next turn so a noisy store cannot starve them.
    if let Some(ev) = pop_before_shutdown(q, |e| e.kind != "interrupt" && !triggers_turn(e)) {
        return Some(ev);
    }
    // 1. Prioritize urgent owner `personal` wakes first (specs/multi-user.md).
    if let Some(ev) =
        pop_before_shutdown(q, |e| is_schedulable_turn(e) && is_urgent_personal_wake(ctx, e))
    {
        record_served_alias(rr, effective_turn_alias(&ev, pri_ref));
        return Some(ev);
    }
    // 2. Give any ready store (including unstamped personal turns) not yet in `rr` a turn first.
    if let Some(ev) = pop_before_shutdown(q, |e| {
        if !is_schedulable_turn(e) {
            return false;
        }
        let alias = effective_turn_alias(e, pri_ref);
        !rr.iter().any(|seen| seen == alias)
    }) {
        record_served_alias(rr, effective_turn_alias(&ev, pri_ref));
        return Some(ev);
    }
    // 3. Round-robin across previously served aliases (least-recently-served first).
    let order: Vec<String> = rr.iter().cloned().collect();
    for alias in &order {
        if let Some(ev) = pop_before_shutdown(q, |e| {
            is_schedulable_turn(e) && effective_turn_alias(e, pri_ref) == alias
        }) {
            record_served_alias(rr, alias);
            return Some(ev);
        }
    }
    None
}

pub(crate) struct PluginTurnDriver {
    pub cfg: TurnConfig,
    pub explicit_retries: bool,
}

impl RunDriver for PluginTurnDriver {
    fn run<'a>(&'a self, ctx: &'a mut Context, q: &'a EventQueue) -> RefFut<'a, Result<Output, String>> {
        let cfg = self.cfg.clone();
        let explicit = self.explicit_retries;
        Box::pin(async move {
            let (stop, bg) = ctx
                .take_run_scope()
                .unwrap_or_else(|| (ctx.cancel.child_token(), JoinSet::new()));
            let guard = TurnStoreClearGuard(ctx);
            drive_turn_loop(guard.0, q.clone(), stop, bg, cfg, explicit).await
        })
    }
}

async fn finish_turn(
    ctx: &mut Context,
    t: &mut TurnCursor,
    outcome: TurnOutcome,
    out: &mut Result<Output, String>,
) -> Option<Preempted> {
    let num = t.num.unwrap();
    t.flush_partial_tool_results(ctx);
    let is_recoverable_failure = matches!(outcome, TurnOutcome::Failure(_));
    let (st, mut repair_reason, denied, mut res) = match outcome {
        TurnOutcome::Completed(txt) => ("completed", "completed".to_string(), None, Ok(txt)),
        TurnOutcome::Denied { plugin, reason, payload, message } => {
            let mut m = Message::user(&message);
            m.role = "model".into();
            ctx.update_turn_state(|s| Arc::make_mut(&mut s.messages).push(m));
            ("denied", reason.clone(), Some((plugin, reason, payload)), Err(message))
        }
        TurnOutcome::StepAborted(msg) => {
            let mut m = Message::user(&msg);
            m.role = "model".into();
            ctx.update_turn_state(|s| Arc::make_mut(&mut s.messages).push(m));
            ("error", msg.clone(), None, Err(msg))
        }
        TurnOutcome::Failure(msg) => ("error", msg.clone(), None, Err(msg)),
    };
    let suppressed = if st == "error" {
        let initial_text = match &res {
            Ok(s) | Err(s) => s.as_str(),
        };
        let summary = summarize_turn_error(initial_text, DEFAULT_ERROR_MAX_CHARS);
        let (consecutive_errors, suppressed) =
            if let Some(policy) = ctx.extensions.get::<TurnRetry>() {
                let live_state = ctx.state_fn();
                let raw = state_get(&live_state, TURN_ERROR_GUARD_KEY).await.ok().flatten();
                let mut preview = TurnErrorGuardState::from_value(raw.as_ref());
                let (cnt, sup) = preview.record_error(&summary, policy::now_epoch_ms(), &policy);
                (cnt.max(1), sup)
            } else {
                (1, false)
            };
        if !suppressed {
            let pl = build_turn_error_payload(TurnErrorInfo {
                turn: num,
                step: t.step,
                steps: t.step,
                summary: &summary,
                consecutive_errors,
                suppressed: false,
                source: &t.source,
                trigger_kind: &t.trigger_kind,
            });
            let te_res = ctx
                .dispatch_turn_event(Event::new(TURN_ERROR_EVENT, pl), num, &t.q, &t.stop)
                .await;
            if is_recoverable_failure && !ctx.turn_state().shutting_down && !ctx.shutting_down {
                if let Ok(dir) = te_res {
                    match dir.effective_decision() {
                        Some(StepDecision::Fail { reason: Some(r) }) => {
                            repair_reason = r.clone();
                            res = Err(r);
                        }
                        Some(StepDecision::Fail { reason: None }) | None => {}
                        Some(StepDecision::Park(park)) => {
                            enter_park(ctx, t, park, ParkedResume::TurnRetry).await;
                            return None;
                        }
                        Some(StepDecision::Retry { after_ms })
                            if t.turn_error_retries < MAX_STEP_DECISION_RETRIES =>
                        {
                            purge_disallowed_interrupts(ctx, &t.q);
                            if let Err(pre) =
                                sleep_preemptible(ctx, &t.q, &t.stop, after_ms).await
                            {
                                return Some(pre);
                            }
                            t.turn_error_retries = t.turn_error_retries.saturating_add(1);
                            reset_step_queue(&t.q, true);
                            return None;
                        }
                        Some(StepDecision::Retry { .. }) => {}
                    }
                }
            }
        }
        Some(suppressed)
    } else {
        None
    };

    let _ = t.num.take();
    t.turn_error_retries = 0;
    t.reset_turn_guards(None);
    let text = match &res {
        Ok(s) | Err(s) => s.as_str(),
    };
    let mut td = json!({
        "turn": num, "step": t.step, "steps": t.step, "status": st,
        "final_text": text, "reply": text
    });
    if let Some(sup) = suppressed {
        td["error"] = json!(text);
        td["turn_error_dispatched"] = json!(true);
        td["suppressed"] = json!(sup);
    } else if res.is_err() {
        td["error"] = json!(text);
    }
    if let Some((plugin, reason, payload)) = denied {
        (td["plugin"], td["reason"], td["event"]) = (json!(plugin), json!(reason), payload);
    }
    let mut repaired = Vec::new();
    ctx.update_turn_state(|s| {
        repaired =
            repair_unmatched_tool_calls_collect(Arc::make_mut(&mut s.messages), &repair_reason);
        s.turns += 1;
    });
    if !repaired.is_empty() {
        emit_repaired_tool_traces(ctx, &t.q, num, &repaired).await;
    }
    let _ = ctx.dispatch_turn_event(Event::new(TURN_DONE_EVENT, td), num, &t.q, &t.stop).await;
    if let Some(slot) = ctx.extensions.get::<DurableTurnSlot>() {
        let phase = match st {
            "completed" => TurnPhase::Done,
            "denied" => TurnPhase::Aborted,
            _ => TurnPhase::Failed,
        };
        let _ = slot.0.finish_terminal(t.step, phase, res.as_ref().err().cloned()).await;
    }
    clear_turn_store(ctx);
    reset_step_queue(&t.q, false);
    t.step = 0;
    *out = res.map(Output::text);
    None
}

async fn step_steer_event(
    ctx: &mut Context,
    t: &mut TurnCursor,
    num: u64,
    mut ev: Event,
    out: &mut Result<Output, String>,
) -> Option<Preempted> {
    let mut trace_ev = ev.clone();
    let parts = ev.take_parts();
    let _ = trace_ev.take_parts();
    let trace_json = if parts.is_empty() {
        json!(&trace_ev)
    } else {
        let mut v = json!(&trace_ev);
        v["parts"] = json!(&parts);
        v
    };
    emit_tr(ctx, t, "event", json!({"mid_turn": true}), trace_json, 0).await;
    let txt = ev.payload["text"].as_str().unwrap_or("").trim().to_string();
    if !txt.is_empty() {
        ctx.update_turn_state(|s| {
            Arc::make_mut(&mut s.messages).push(Message {
                parts: parts.clone(),
                ..Message::user(&txt)
            });
        });
    }
    let steer_ev = Event::new(contract::TURN_STEER_EVENT, ev.payload)
        .with_meta(ev.meta)
        .with_parts(parts);
    if let Err((_, r)) = ctx.dispatch_turn_event(steer_ev, num, &t.q, &t.stop).await {
        return finish_turn(ctx, t, TurnOutcome::StepAborted(format!("[step aborted: {r}]")), out)
            .await;
    }
    if t.parked.as_ref().is_some_and(|p| {
        p.park.wake_on.iter().any(|pat| matches_event_pattern(pat, contract::TURN_STEER_EVENT))
    }) {
        if let Err(pre) = resume_park(ctx, t, "event", Some(contract::TURN_STEER_EVENT)).await {
            return Some(pre);
        }
    } else if t.parked.is_none() {
        reset_step_queue(&t.q, true);
    }
    None
}

fn activate_pending_scope(ctx: &mut Context, scope_val: &Value, base: &TurnBase<'_>) {
    let trusted = ctx.trusted();
    let mut probe = BTreeMap::new();
    if let Some(stores) = trusted.get(TRUSTED_STORES_KEY) {
        probe.insert(TRUSTED_STORES_KEY.to_string(), stores.clone());
    }
    probe.insert(TRUSTED_TURN_STORE_KEY.to_string(), scope_val.clone());
    let is_personal = !classify_turn_store_trust(&probe).is_shared()
        && matches!(
            TrustedConfig::parse_turn_store_partition(
                Some(scope_val),
                trusted.get(TRUSTED_STORES_KEY),
            ),
            Ok(Some((_, TrustedConfig::TRUST_TIER_OWNER, _)))
        );
    let (init_prompt, init_tools) = if is_personal {
        (base.prompt, base.shared_tools)
    } else {
        (base.shared_prompt, &[][..])
    };
    TrustedConfig::activate_turn_partition(ctx, scope_val, init_prompt, init_tools);
    if !is_personal && !TrustedConfig::is_in_non_default_partition(ctx) {
        ctx.update_turn_state(|s| s.system_prompt = base.shared_prompt.into());
    }
    TrustedConfig::set_pending_trace_turn_store(ctx, scope_val.clone());
}

async fn step_start_turn_event(
    ctx: &mut Context,
    t: &mut TurnCursor,
    mut ev: Event,
    base: &TurnBase<'_>,
    out: &mut Result<Output, String>,
) -> Option<Preempted> {
    clear_turn_store(ctx);
    let turn_ok = triggers_turn(&ev);
    let pending_scope = build_turn_store_scope(ctx, &ev);
    if let Some((_, ref scope_val)) = pending_scope {
        activate_pending_scope(ctx, scope_val, base);
    }
    let pre_seq = if TrustedConfig::has_ever_partitioned(ctx) {
        0
    } else {
        ctx.turn_state().turns
    };
    ctx.emit_trace_event(
        &t.q,
        &t.stop,
        TraceRecord { kind: "event", seq: pre_seq, input: Value::Null, output: json!(&ev), ms: 0 },
    )
    .await;
    if let Err((p, r)) = ctx.dispatch_turn_event(ev.clone(), pre_seq, &t.q, &t.stop).await {
        if turn_ok {
            let _ = TrustedConfig::take_pending_trace_turn_store(ctx);
            let next_turn = ctx.turn_state().turns + 1;
            let mut td = json!({
                "turn": next_turn, "step": t.step, "steps": t.step,
                "status": "denied", "event": &ev.kind, "plugin": p, "reason": r,
                "payload": &ev.payload
            });
            if let Some((origin_alias, scope_val)) = pending_scope {
                ctx.set_trusted(TRUSTED_TURN_STORE_KEY, scope_val);
                if let Some(alias) = origin_alias {
                    td["store_alias"] = json!(alias);
                } else if has_wake_origin_meta(&ev) {
                    td["store_alias"] = json!("");
                }
            }
            let _ = ctx
                .dispatch_turn_event(Event::new(TURN_DONE_EVENT, td), next_turn, &t.q, &t.stop)
                .await;
        }
        clear_turn_store(ctx);
        return None;
    }
    let text = ev.payload["text"].as_str().unwrap_or("").trim().to_string();
    if ctx.shutting_down || ctx.turn_state().shutting_down || text.is_empty() || !turn_ok {
        clear_turn_store(ctx);
        return None;
    }
    let _ = TrustedConfig::take_pending_trace_turn_store(ctx);
    let scope_alias = if let Some((origin_alias, scope_val)) = pending_scope {
        ctx.set_trusted(TRUSTED_TURN_STORE_KEY, scope_val);
        origin_alias
    } else {
        clear_turn_store(ctx);
        None
    };
    let is_non_default = TrustedConfig::is_in_non_default_partition(ctx);
    let trusted_now = ctx.trusted();
    let is_shared_turn = classify_turn_store_trust(&trusted_now).is_shared();
    let turn_prompt = if is_shared_turn
        || TrustedConfig::turn_store_partition_key(&trusted_now).is_err()
    {
        base.shared_prompt
    } else {
        base.prompt
    };
    ctx.emit_router().reset_depth();
    let num = ctx.turn_state().turns + 1;
    (t.num, t.step, t.text) = (Some(num), 0, String::new());
    t.reset_turn_guards(read_compaction_count(ctx).await);
    let base_tools = if is_non_default { base.shared_tools } else { base.tools };
    let mut turn_tools =
        ctx.pinned_wire_tool_specs().map_or_else(|| base_tools.to_vec(), |p| (*p).clone());
    if is_shared_turn {
        let mut probe = ctx.turn_state();
        probe.tool_specs = turn_tools.clone();
        let doors = ctx.tool_doors();
        if let Some(allowed) = filter_shared_turn_tool_names(ctx, &probe, &doors, None) {
            let allow_set: BTreeSet<&str> = allowed.iter().map(String::as_str).collect();
            turn_tools.retain(|s| s["name"].as_str().is_some_and(|n| allow_set.contains(n)));
        }
    }
    let names: Vec<String> = if is_non_default {
        turn_tools.iter().filter_map(|s| s["name"].as_str().map(str::to_string)).collect()
    } else {
        base.tools.iter().filter_map(|s| s["name"].as_str().map(str::to_string)).collect()
    };
    ctx.update_turn_state(|s| {
        s.system_prompt = turn_prompt.into();
        s.tool_specs = turn_tools;
    });
    emit_tr(ctx, t, "config", json!({"turn": num}), json!({"prompt": turn_prompt, "tools": names}), 0).await;
    let src = ev.payload["source"].as_str().unwrap_or(&ev.kind).to_string();
    (t.source, t.trigger_kind) = (src.clone(), ev.kind.clone());
    let mut ts_pl = json!({
        "turn": num, "trigger_kind": &ev.kind, "source": src, "user_input": &text
    });
    if !is_shared_turn {
        let cwd = std::env::current_dir().ok().map(|p| p.to_string_lossy().into_owned());
        ts_pl["cwd"] = json!(cwd);
    }
    if let Some(alias) = scope_alias {
        ts_pl["store_alias"] = json!(alias);
    }
    let ts = ctx
        .dispatch_turn_event(Event::new(TURN_START_EVENT, ts_pl), num, &t.q, &t.stop)
        .await;
    if ts.is_ok() {
        ctx.apply_tool_policy_now();
    }
    // Re-baseline after `turn.start` in case a plugin hydrated persisted compaction state on start.
    t.reset_turn_guards(read_compaction_count(ctx).await);
    let conv_section = if ts.is_ok() {
        crate::turn::load_turn_conversation_automations(ctx, &ev, num).await
    } else {
        None
    };
    t.conversation_automations = conv_section.clone();
    let trig = json!(&ev);
    let parts = ev.take_parts();
    ctx.update_turn_state(|s| {
        if let Some(ref sec) = conv_section {
            impromptu_core::pkg::runtime::append_system_prompt(&mut s.system_prompt, sec);
        }
        let sys = s.system_prompt.trim().to_string();
        if !sys.is_empty() {
            let msgs = Arc::make_mut(&mut s.messages);
            if let Some(m) = msgs.first_mut().filter(|m| m.role == "system") {
                m.content = sys;
            } else {
                msgs.insert(0, Message { role: "system".into(), ..Message::user(sys) });
            }
        } else if s.messages.first().is_some_and(|m| {
            m.role == "system" && crate::turn::is_only_conversation_automations_section(&m.content)
        }) {
            Arc::make_mut(&mut s.messages).remove(0);
        }
        Arc::make_mut(&mut s.messages).push(Message { parts, ..Message::user(text) });
    });
    if let Err((p, r)) = ts {
        return finish_turn(
            ctx,
            t,
            TurnOutcome::Denied {
                plugin: p,
                message: format!("[turn denied: {r}]"),
                reason: r,
                payload: trig,
            },
            out,
        )
        .await;
    }
    reset_step_queue(&t.q, true);
    None
}

async fn step_ev(
    ctx: &mut Context,
    t: &mut TurnCursor,
    (cfg, explicit_retries): (&TurnConfig, bool),
    ev: Event,
    base: &TurnBase<'_>,
    out: &mut Result<Output, String>,
) -> Option<Preempted> {
    if t.num.is_some() {
        // Drop any queued cross-store non-primary interrupts (including lower-priority ones)
        // before `step_model`/`step_tools` enters `race_preempt`; never re-push them.
        purge_disallowed_interrupts(ctx, &t.q);
    }
    match (ev.kind.as_str(), t.num) {
        ("interrupt", Some(_)) => interrupt_allowed_for_active_turn(ctx, &ev).then(|| {
            let payload =
                if steer_matches_active_turn(ctx, &ev) { ev.payload } else { Value::Null };
            Preempted::from_reason(PreemptReason::Interrupt(payload))
        }),
        ("interrupt", None) => None,
        ("shutdown", _) => {
            ctx.update_turn_state(|s| s.shutting_down = true);
            if ev.payload["force"] == true {
                return Some(Preempted {
                    reason: PreemptReason::ForceShutdown,
                    mid_turn_event: t
                        .num
                        .is_some()
                        .then(|| Box::new(sanitize_shutdown_for_trace(ctx, &ev))),
                });
            }
            if t.num.is_some() {
                let traced = sanitize_shutdown_for_trace(ctx, &ev);
                emit_tr(ctx, t, "event", json!({"mid_turn": true}), json!(&traced), 0).await;
                return finish_turn(ctx, t, TurnOutcome::Completed(t.text.clone()), out).await;
            }
            None
        }
        (contract::MODEL_CALL_EVENT, Some(_)) => match step_model(ctx, t, cfg, explicit_retries).await {
            Err(h) => Some(h),
            Ok(Some(outcome)) => finish_turn(ctx, t, outcome, out).await,
            Ok(None) => None,
        },
        (contract::TOOL_EXEC_EVENT, Some(_)) => {
            let calls = serde_json::from_value(ev.payload).unwrap_or_default();
            match step_tools(ctx, t, cfg, calls).await {
                Err(h) => Some(h),
                Ok(Some(outcome)) => finish_turn(ctx, t, outcome, out).await,
                Ok(None) => None,
            }
        }
        (contract::TURN_STEER_EVENT, Some(num))
            if !is_non_turn(&ev) && steer_matches_active_turn(ctx, &ev) =>
        {
            step_steer_event(ctx, t, num, ev, out).await
        }
        (contract::TURN_STEER_EVENT, Some(_)) if !steer_matches_active_turn(ctx, &ev) => {
            t.q.push(ev);
            None
        }
        (_, Some(num)) => {
            if is_cross_store_event(ctx, &ev) {
                if !is_non_turn(&ev) || !non_turn_allowed_mid_turn(ctx, &ev) {
                    t.q.push(ev);
                    return None;
                }
                let guard = TurnStoreSuspendGuard::new(ctx);
                if let Some((_, scope_val)) = build_turn_store_scope(guard.ctx, &ev) {
                    let is_non_default = !matches!(
                        TrustedConfig::non_default_turn_partition_with_stores(
                            Some(&scope_val),
                            guard.ctx.trusted().get(TRUSTED_STORES_KEY),
                        ),
                        Ok(None)
                    );
                    if is_non_default {
                        activate_pending_scope(guard.ctx, &scope_val, base);
                    }
                }
                let _ = guard.ctx.dispatch_turn_event(ev, 0, &t.q, &t.stop).await;
                return None;
            }
            let wake_kind = t
                .parked
                .as_ref()
                .and_then(|p| p.matched_wake(&ev))
                .map(str::to_string);
            emit_tr(ctx, t, "event", json!({"mid_turn": true}), json!(&ev), 0).await;
            if ctx.dispatch_turn_event(ev, num, &t.q, &t.stop).await.is_ok() {
                if let Some(ref wk) = wake_kind {
                    if let Err(pre) = resume_park(ctx, t, "event", Some(wk)).await {
                        return Some(pre);
                    }
                }
            }
            None
        }
        (_, None) => step_start_turn_event(ctx, t, ev, base, out).await,
    }
}

fn is_non_turn(ev: &Event) -> bool {
    crate::event_is_non_turn(ev)
}

fn triggers_turn(ev: &Event) -> bool {
    crate::event_triggers_turn(ev)
}

/// Drive the turn loop on `ctx`: bare `Turn` makes a single attempt per step unless a
/// `model.error` policy callback (such as `TurnRetry` or `compaction`) explicitly returns
/// `retry = true`, bounded by `TurnRetry.max_model_retries` / `TurnConfig::default()`.
pub async fn run_turn_loop(ctx: &mut Context) -> Result<Output, String> {
    run_turn_loop_inner(ctx, TurnConfig::default(), false).await
}

/// Drive the turn loop on `ctx` using explicit `cfg` (spawning background `ctx.sources` and
/// dispatching `app.start` / `app.shutdown`).
pub async fn run_turn_loop_with(ctx: &mut Context, cfg: TurnConfig) -> Result<Output, String> {
    run_turn_loop_inner(ctx, cfg, true).await
}

async fn run_turn_loop_inner(
    ctx: &mut Context,
    cfg: TurnConfig,
    explicit_retries: bool,
) -> Result<Output, String> {
    install_host_hooks(ctx);
    let prev = ctx.run_driver();
    ctx.set_run_driver(Arc::new(PluginTurnDriver { cfg, explicit_retries }));
    let res = ctx.run().await;
    ctx.set_run_driver_opt(prev);
    res
}

fn resolve_seed_turn_config(ctx: &Context, cfg: &TurnConfig, explicit_retries: bool) -> TurnConfig {
    let mut out = cfg.clone();
    if !explicit_retries {
        // Default single-attempt (`0`) when `TurnRetry` is not installed; preserves a recorded
        // `turn.max_model_retries` restored by `impromptu_tape::replay` on a fresh `Context`.
        out.max_model_retries = match ctx.extensions.get::<TurnRetry>() {
            Some(rp) => rp.max_model_retries,
            None => ctx
                .turn_state()
                .plugin_state
                .get(TURN_STATE_KEY)
                .and_then(|v| v.get("max_model_retries"))
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0),
        };
    }
    out
}

async fn compute_turn_backoff_deadline(
    ctx: &Context,
    in_turn: bool,
    has_pending_turn: bool,
    bg_empty: bool,
) -> Option<Instant> {
    if in_turn || (!has_pending_turn && bg_empty) || ctx.extensions.get::<TurnRetry>().is_none() {
        return None;
    }
    let live_state = ctx.state_fn();
    let raw = state_get(&live_state, TURN_ERROR_GUARD_KEY).await.ok().flatten();
    let guard = TurnErrorGuardState::from_value(raw.as_ref());
    let now_ms = policy::now_epoch_ms();
    guard
        .backoff_until_ms
        .filter(|&until| until > now_ms)
        .map(|until| Instant::now() + Duration::from_millis(until - now_ms))
}

async fn await_next_turn_event(
    ctx: &Context,
    t: &TurnCursor,
    bg: &mut JoinSet<()>,
    park_wake: &Option<(Vec<String>, Option<Instant>)>,
    backoff_deadline: Option<Instant>,
    has_pending_turn: bool,
) -> Result<Option<Event>, Option<PreemptReason>> {
    let in_turn = t.num.is_some();
    let unbounded_park = park_wake.as_ref().is_some_and(|(_, dl)| dl.is_none());
    let park_accept_eof_shutdown = park_wake.as_ref().is_some_and(|(wake_on, dl)| {
        dl.is_none()
            && bg.is_empty()
            && !has_pending_event(&t.q, |e| {
                e.kind == "interrupt" || park_event_matches_active_turn(ctx, wake_on, e)
            })
    });
    let has_tools = in_turn
        && park_wake.is_none()
        && has_pending_event(&t.q, |e| e.kind == contract::TOOL_EXEC_EVENT);
    let want = |e: &Event| {
        if let Some((ref wake_on, _)) = park_wake {
            return e.kind == "interrupt"
                || (e.kind == "shutdown"
                    && (e.priority > 0 || e.payload["force"] == true || park_accept_eof_shutdown))
                || park_event_matches_active_turn(ctx, wake_on, e)
                || (is_non_turn(e)
                    && non_turn_allowed_mid_turn(ctx, e)
                    && !matches!(
                        e.kind.as_str(),
                        "shutdown" | contract::MODEL_CALL_EVENT | contract::TOOL_EXEC_EVENT
                    ));
        }
        if backoff_deadline.is_some() {
            return e.kind == "shutdown" || e.kind == "interrupt" || !triggers_turn(e);
        }
        !in_turn
            || matches!(e.kind.as_str(), contract::TOOL_EXEC_EVENT | "interrupt")
            || (is_non_turn(e)
                && non_turn_allowed_mid_turn(ctx, e)
                && !matches!(e.kind.as_str(), "shutdown" | contract::MODEL_CALL_EVENT))
            || (!has_tools
                && (e.kind == contract::MODEL_CALL_EVENT
                    || (e.kind == contract::TURN_STEER_EVENT
                        && e.priority > 0
                        && steer_matches_active_turn(ctx, e))))
            || (e.kind == "shutdown" && (e.priority > 0 || e.payload["force"] == true))
    };
    if let Some((_, Some(dl))) = park_wake {
        return match tokio::time::timeout_at(*dl, ctx.await_queue_event(&t.q, &t.stop, None, want))
            .await
        {
            Ok(Ok(ev)) => Ok(ev),
            Ok(Err(r)) => Err(Some(r)),
            Err(_) => Err(None), // park timeout sentinel
        };
    }
    if let Some(dl) = backoff_deadline {
        let bg_opt = (!has_pending_turn).then_some(bg);
        return match tokio::time::timeout_at(dl, ctx.await_queue_event(&t.q, &t.stop, bg_opt, want))
            .await
        {
            Ok(Ok(ev)) => Ok(ev),
            Ok(Err(r)) => Err(Some(r)),
            Err(_) => Ok(None),
        };
    }
    let bg_opt = (!in_turn || (unbounded_park && !bg.is_empty())).then_some(bg);
    ctx.await_queue_event(&t.q, &t.stop, bg_opt, want).await.map_err(Some)
}

async fn handle_preemption(
    ctx: &mut Context,
    t: &mut TurnCursor,
    pre: Preempted,
    outcome: &mut Result<Output, String>,
) -> bool {
    let trace_seq = t.num.unwrap_or_else(|| {
        if TrustedConfig::has_ever_partitioned(ctx) {
            0
        } else {
            ctx.turn_state().turns
        }
    });
    let allow_irq_payload = pre.mid_turn_event.as_deref().is_none_or(|ev| {
        ev.kind != "interrupt"
            || (interrupt_allowed_for_active_turn(ctx, ev) && steer_matches_active_turn(ctx, ev))
    });
    if allow_irq_payload {
        if let Some(ev) = pre.mid_turn_event {
            let traced = if ev.kind == "shutdown" {
                sanitize_shutdown_for_trace(ctx, &ev)
            } else {
                *ev
            };
            emit_tr_uncancelled(
                ctx,
                &t.q,
                trace_seq,
                "event",
                json!({"mid_turn": true}),
                json!(&traced),
            )
            .await;
        }
    }
    reset_step_queue(&t.q, false);
    t.flush_partial_tool_results(ctx);
    let status_reason = pre.reason.status_reason().to_string();
    let mut repaired = Vec::new();
    ctx.update_turn_state(|s| {
        repaired =
            repair_unmatched_tool_calls_collect(Arc::make_mut(&mut s.messages), &status_reason);
        if pre.reason == PreemptReason::ForceShutdown {
            s.shutting_down = true;
        }
    });
    if !repaired.is_empty() {
        emit_repaired_tool_traces(ctx, &t.q, trace_seq, &repaired).await;
    }
    if let Some(num) = t.num.take() {
        let mut td = json!({
            "turn": num,
            "step": t.step,
            "steps": t.step,
            "status": "preempted",
            "reason": pre.reason.status_reason(),
            "force_stop": pre.reason.is_force_stop()
        });
        if allow_irq_payload {
            if let Some(p) = pre.reason.interrupt_payload() {
                td["interrupt"] = p.clone();
            }
        }
        let uncancelled;
        let td_stop = if pre.reason.is_force_stop() {
            uncancelled = CancellationToken::new();
            &uncancelled
        } else {
            &t.stop
        };
        let _ = ctx.dispatch_turn_event(Event::new(TURN_DONE_EVENT, td), num, &t.q, td_stop).await;
        if let Some(slot) = ctx.extensions.get::<DurableTurnSlot>() {
            let _ = slot
                .0
                .finish_terminal(
                    t.step,
                    TurnPhase::Aborted,
                    Some(pre.reason.status_reason().to_string()),
                )
                .await;
        }
        clear_turn_store(ctx);
        t.step = 0;
        t.turn_error_retries = 0;
        t.reset_turn_guards(None);
    } else {
        clear_turn_store(ctx);
    }
    if let Some(r) = pre.reason.halt_error() {
        if pre.reason == PreemptReason::ForceShutdown {
            ctx.update_turn_state(|s| s.shutting_down = true);
        }
        *outcome = Err(r.into());
        return true;
    }
    false
}

async fn handle_idle_or_orphaned_park(
    ctx: &mut Context,
    t: &mut TurnCursor,
    park_wake: &Option<(Vec<String>, Option<Instant>)>,
    outcome: &mut Result<Output, String>,
) -> Option<Preempted> {
    let unbounded_park = park_wake.as_ref().is_some_and(|(_, dl)| dl.is_none());
    if unbounded_park {
        let has_wake_or_shutdown = park_wake.as_ref().is_some_and(|(wake_on, _)| {
            has_pending_event(&t.q, |e| {
                e.kind == "shutdown"
                    || e.kind == "interrupt"
                    || park_event_matches_active_turn(ctx, wake_on, e)
            })
        });
        if has_wake_or_shutdown {
            return None;
        }
        ctx.update_turn_state(|s| s.shutting_down = true);
        let reason = t
            .parked
            .as_ref()
            .map(|p| p.park.reason.clone())
            .unwrap_or_else(|| "parked".into());
        return finish_turn(
            ctx,
            t,
            TurnOutcome::Failure(format!("[turn parked with no active wake source: {reason}]")),
            outcome,
        )
        .await;
    }
    if !has_pending_event(&t.q, |e| {
        !matches!(e.kind.as_str(), "shutdown" | "interrupt") && triggers_turn(e)
    }) {
        ctx.update_turn_state(|s| s.shutting_down = true);
    }
    None
}

async fn drive_turn_loop(
    ctx: &mut Context,
    q: EventQueue,
    stop: CancellationToken,
    mut bg: JoinSet<()>,
    cfg: TurnConfig,
    explicit_retries: bool,
) -> Result<Output, String> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    install_host_hooks(ctx);
    clear_turn_store(ctx);
    if !ctx.has_state() {
        ctx.enable_memory_state();
    }
    let rid = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let mut t = TurnCursor {
        q,
        stop,
        num: None,
        step: 0,
        text: String::new(),
        source: String::new(),
        trigger_kind: String::new(),
        parked: None,
        resume_model: None,
        resume_tools: None,
        turn_error_retries: 0,
        compactions_in_turn: 0,
        compactions_since_progress: 0,
        last_seen_compaction_count: None,
        file_writes_in_turn: 0,
        steps_since_write: 0,
        last_tool_batch_sig: None,
        identical_tool_streak: 0,
        conversation_automations: None,
    };
    let raw_bt = ctx.base_tool_specs();
    let had_pinned = ctx.pinned_wire_tool_specs().is_some();
    let initial_tools =
        ctx.pinned_wire_tool_specs().map_or_else(|| raw_bt.clone(), |p| (*p).clone());
    let sys0 = ctx.system_prompt();
    ctx.update_turn_state(|s| {
        s.shutting_down = false;
        s.system_prompt = sys0.clone();
        s.tool_specs = initial_tools;
    });
    if let Err((plugin, reason)) = ctx
        .dispatch_turn_event(
            Event::new("app.start", json!({"runtime_id": rid, "base_tools": raw_bt})),
            0,
            &t.q,
            &t.stop,
        )
        .await
    {
        let msg = format!("app.start failed ({plugin}): {reason}");
        eprintln!("[turn] {msg}");
        return Err(msg);
    }
    let after_start = ctx.turn_state();
    if classify_turn_store_trust(&ctx.trusted()).is_shared() {
        ctx.set_system_prompt(sys0.clone());
    } else {
        ctx.set_system_prompt(after_start.system_prompt.clone());
    }
    let (bp, bt) = (after_start.system_prompt, after_start.tool_specs);
    let shared_bt = if had_pinned { raw_bt } else { bt.clone() };
    let turn_base = TurnBase {
        prompt: &bp,
        shared_prompt: &sys0,
        tools: &bt,
        shared_tools: &shared_bt,
    };
    ctx.spawn_sources(&t.q, &t.stop, &mut bg);
    let mut outcome = Ok(Output::default());
    let mut store_rr: VecDeque<String> = VecDeque::new();
    while !(ctx.shutting_down || ctx.turn_state().shutting_down) || t.num.is_some() {
        let in_turn = t.num.is_some();
        let park_wake = t.parked.as_ref().map(|p| (p.park.wake_on.clone(), p.deadline));
        let unbounded_park = park_wake.as_ref().is_some_and(|(_, dl)| dl.is_none());
        if !in_turn || unbounded_park {
            while bg.try_join_next().is_some() {}
        }
        let has_pending_turn = !in_turn
            && has_pending_event(&t.q, |e| {
                !matches!(e.kind.as_str(), "shutdown" | "interrupt") && triggers_turn(e)
            });
        let backoff_deadline =
            compute_turn_backoff_deadline(ctx, in_turn, has_pending_turn, bg.is_empty()).await;
        let deadline_expired = ctx.deadline.is_some_and(|d| std::time::Instant::now() >= d);
        let fair_ev = (!in_turn
            && park_wake.is_none()
            && backoff_deadline.is_none()
            && !t.stop.is_cancelled()
            && !deadline_expired)
            .then(|| pop_next_fair_turn_event(ctx, &t.q, &mut store_rr))
            .flatten();
        let awaited = if let Some(ev) = fair_ev {
            Ok(Some(ev))
        } else {
            let res = await_next_turn_event(
                ctx,
                &t,
                &mut bg,
                &park_wake,
                backoff_deadline,
                has_pending_turn,
            )
            .await;
            if let Ok(Some(ref ev)) = res {
                if !in_turn && is_schedulable_turn(ev) {
                    let pri_alias = primary_store_info(ctx).map(|p| p.alias);
                    if wake_origin_alias(ev).is_some() || pri_alias.is_some() {
                        record_served_alias(
                            &mut store_rr,
                            effective_turn_alias(ev, pri_alias.as_deref()),
                        );
                    }
                }
            }
            res
        };
        if backoff_deadline.is_some() && matches!(awaited, Ok(None)) {
            continue;
        }
        let preempt = match awaited {
            Err(None) => resume_park(ctx, &mut t, "timeout", None).await.err(),
            Err(Some(reason)) => Some(Preempted::from_reason(reason)),
            Ok(None) => handle_idle_or_orphaned_park(ctx, &mut t, &park_wake, &mut outcome).await,
            Ok(Some(ev)) => {
                let seed_cfg = resolve_seed_turn_config(ctx, &cfg, explicit_retries);
                step_ev(ctx, &mut t, (&seed_cfg, explicit_retries), ev, &turn_base, &mut outcome)
                    .await
            }
        };
        if let Some(pre) = preempt {
            if handle_preemption(ctx, &mut t, pre, &mut outcome).await {
                break;
            }
        }
    }
    clear_turn_store(ctx);
    shutdown_sources(&t.stop, &mut bg).await;
    let final_turns = ctx.turn_state().turns;
    let _ = ctx
        .dispatch_turn_event(
            Event::new("app.shutdown", json!({"runtime_id": rid})),
            final_turns,
            &t.q,
            &CancellationToken::new(),
        )
        .await;
    outcome
}

/// Queue one prompt + graceful shutdown onto `ctx` and run a single turn via [`run_turn_loop`].
pub async fn run_single_turn_prompt(
    ctx: &mut Context,
    prompt: impl Into<String>,
) -> Result<String, String> {
    let q = ctx.event_queue.get_or_insert_with(EventQueue::default).clone();
    q.push(Event::new("external", json!({"source": "cli", "text": prompt.into()})));
    q.push(Event::new("shutdown", Value::Null));
    let out = run_turn_loop(ctx).await?;
    Ok(output_to_tool_text(out.value))
}
