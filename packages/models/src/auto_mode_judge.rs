//! Isolated single-shot tool-less model runner for `AutoMode` authorization.
//!
//! Invokes [`ModelRouter`] (via [`RouteReason::Direct`]), [`OopModelRouter`], candidate models,
//! or the active [`Model`] with `tools: &[]`, preserving the executor's `ModelSlot` and KV prefix.

use crate::plugin_model::OopModelRouter;
use crate::policy::{active_router_from_ctx, lookup_candidate_model};
use crate::router::ModelRouter;
use crate::virtual_model::RouteReason;
use impromptu_core::agent::model::ModelSlot;
use impromptu_core::agent::{ActiveModelSlot, Message, Model, ModelReply, StreamChunk};
use impromptu_core::Context;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Captured model handles resolved from a `Context` without mutating `ModelSlot` or branch state.
#[derive(Clone, Default)]
pub struct ToollessJudgeHandles {
    pub router: Option<ModelRouter>,
    pub oop_router: Option<Arc<OopModelRouter>>,
    pub candidate: Option<Arc<dyn Model>>,
    pub fallback: Option<Arc<dyn Model>>,
}

impl ToollessJudgeHandles {
    /// Captures all available judge routing handles from `ctx` for an optional `judge_model`.
    pub fn from_context(ctx: &Context, judge_model: Option<&str>) -> Option<Self> {
        let router = active_router_from_ctx(ctx);
        let fallback = ctx.extensions.get::<ModelSlot>().map(|s| Arc::clone(&s.0));
        let oop_router = fallback.as_ref().and_then(|m| {
            let any = m.as_any()?;
            any.downcast_ref::<OopModelRouter>().map(|r| Arc::new(r.clone()))
        });
        let target = judge_model
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let candidate = target.and_then(|t| lookup_candidate_model(ctx, t));
        if router.is_none() && oop_router.is_none() && candidate.is_none() && fallback.is_none() {
            return None;
        }
        Some(Self { router, oop_router, candidate, fallback })
    }

    /// Executes a single-shot tool-less completion (`tools: &[]`) against the resolved model.
    pub async fn complete_toolless(
        &self,
        judge_model: Option<&str>,
        messages: &[Message],
        cancel: CancellationToken,
    ) -> Result<(String, Option<String>, ModelReply), String> {
        let target = judge_model
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut sink = |_: StreamChunk| {};

        if let Some(ref c) = self.candidate {
            let reply = c.complete_cancellable(messages, &[], cancel, &mut sink).await?;
            let mid = target
                .map(str::to_string)
                .or_else(|| c.model_id())
                .unwrap_or_else(|| "judge".into());
            return Ok((mid, None, reply));
        }

        if let Some(ref router) = self.router {
            if let Some(t) = target {
                if router.has_model(t) {
                    let reply = router
                        .complete_model_with_reason_cancellable(
                            t,
                            RouteReason::Direct,
                            messages,
                            &[],
                            cancel,
                            &mut sink,
                        )
                        .await?;
                    return Ok((t.to_string(), None, reply));
                }
            } else if let Some(mid) = router.model_id() {
                let reply = router
                    .complete_model_with_reason_cancellable(
                        &mid,
                        RouteReason::Direct,
                        messages,
                        &[],
                        cancel,
                        &mut sink,
                    )
                    .await?;
                return Ok((mid, None, reply));
            }
        }

        if let Some(ref oop) = self.oop_router {
            let active = oop.active_model.as_ref().and_then(ActiveModelSlot::get);
            let spec = target.or(active.as_deref()).or(oop.default_model.as_deref());
            let (provider, resolved, reply) = oop
                .complete_for_spec(spec, messages, &[], cancel, &mut sink)
                .await?;
            return Ok((resolved, Some(provider), reply));
        }

        if let Some(ref fb) = self.fallback {
            if let Some(t) = target {
                return Err(format!("auto_mode judge_model '{t}' is not registered"));
            }
            let reply = fb.complete_cancellable(messages, &[], cancel, &mut sink).await?;
            let mid = fb.model_id().unwrap_or_else(|| "judge".into());
            return Ok((mid, None, reply));
        }

        Err("no model registered for auto_mode judge".into())
    }
}
