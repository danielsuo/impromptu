//! Test-only in-process `impromptu_turn` host bridge for `CompactionRuntime`.
//!
//! `impromptu_compaction` depends only on `impromptu_core` in production and communicates with
//! the turn loop over `core::rpc`; integration tests that exercise `CompactionRuntime` against
//! `impromptu_turn::Turn` without spawning a subprocess attach it through this bridge.

use impromptu_compaction::{contract, CompactionRuntime};
use impromptu_core::pkg::runtime::opt_trimmed;
use impromptu_core::{Context, Event, Func, Input, Output};
use impromptu_turn::{
    ContextTurnExt, InputTurnExt, OutputTurnExt, StatePatch as TurnStatePatch, TrustedConfig,
};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn install_compaction(ctx: &mut Context, runtime: &CompactionRuntime) {
    impromptu_turn::install_host_hooks(ctx);
    if runtime.active_role().is_none() {
        if let Some(role) = ctx
            .trusted()
            .get("role")
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
        {
            runtime.set_host_identity(Some(&role), None);
        }
    }
    let rt = runtime.clone();
    ctx.func(Func::on(
        contract::PLUGIN_NAME,
        contract::COMPACTION_CONSUMED_EVENTS.iter().copied(),
        move |inp: Input, _state| {
            let rt = rt.clone();
            async move {
                let st_val = serde_json::to_value(inp.turn_state())
                    .map_err(|e| format!("encode turn state: {e}"))?;
                let mut trusted = inp
                    .ctx()
                    .map_or_else(BTreeMap::new, |c| (*c.trusted()).clone());
                if trusted.get("turn_store").is_none_or(Value::is_null) {
                    if let Some(ts) = inp.ctx().and_then(TrustedConfig::effective_turn_store) {
                        trusted.insert("turn_store".into(), ts);
                    }
                }
                let res = rt
                    .handle_event_with_trusted(
                        &inp.event.kind,
                        inp.event.payload,
                        Some(st_val),
                        None,
                        &trusted,
                    )
                    .map_err(|e| e.message)?;
                let mut out = Output::default()
                    .with_retry(res.retry)
                    .with_compact(res.compact);
                if let Some(patch) = res.patch {
                    let wire = serde_json::to_value(patch)
                        .map_err(|e| format!("encode state patch: {e}"))?;
                    let turn_patch: TurnStatePatch = serde_json::from_value(wire)
                        .map_err(|e| format!("decode state patch: {e}"))?;
                    out = out.with_patch(turn_patch);
                }
                out.emit = res
                    .emit
                    .into_iter()
                    .map(|em| Event::new(em.kind, em.payload).with_priority(em.priority))
                    .collect();
                Ok(out)
            }
        },
    ));
}
