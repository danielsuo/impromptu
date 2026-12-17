//! `PoolCaps` (Store scope): CAS-serialized concurrency caps across active/starting agent Actor
//! Nodes and `status:in_progress` task Nodes, partitioned under `swarm.pool.<selector>.count`.

use crate::store_util::{
    has_tag, parse_before_commit, project_batch_nodes, read_state_typed, sanitize_state_segment,
    ProjectedNode,
};
use impromptu_core::{Context, Event, Func, Input, Output, Plugin, StateFn};
use crate::actors::{TAG_ACTOR, TAG_AGENT, TAG_OFFLINE};
use impromptu_store::EVENT_STORE_COMMIT_BEFORE;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const POOL_CAPS_NAME: &str = "pool_caps";
pub const EVENT_TRACE_POOL_CAP_REACHED: &str = "trace.pool_cap_reached";

fn default_true() -> bool {
    true
}

/// Persisted CAS-guarded counter under `swarm.pool.<selector>.count`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolCountState {
    pub count: usize,
    #[serde(default)]
    pub members: BTreeSet<String>,
}

/// Store-scoped concurrency cap rule (`name() == "pool_caps"`).
///
/// Keys in `caps` are tag selectors (single tags such as `"role:worker"` or `"model:pro"`, or
/// `+`-joined conjunctions such as `"channel:core+role:worker"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PoolCaps {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub caps: BTreeMap<String, usize>,
    #[serde(default = "default_true")]
    pub count_actors: bool,
    #[serde(default = "default_true")]
    pub count_tasks: bool,
}

impl Default for PoolCaps {
    fn default() -> Self {
        Self {
            enabled: true,
            caps: BTreeMap::new(),
            count_actors: true,
            count_tasks: true,
        }
    }
}

impl PoolCaps {
    pub fn with_caps<I, K>(caps: I) -> Self
    where
        I: IntoIterator<Item = (K, usize)>,
        K: Into<String>,
    {
        Self {
            caps: caps
                .into_iter()
                .map(|(k, v)| (k.into().trim().to_ascii_lowercase(), v))
                .filter(|(k, _)| !k.is_empty())
                .collect(),
            ..Self::default()
        }
    }

    pub fn state_key(selector: &str) -> String {
        format!("swarm.pool.{}.count", sanitize_state_segment(selector))
    }
}

impl Plugin for PoolCaps {
    fn name(&self) -> &str {
        POOL_CAPS_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let cfg = self.clone();
        ctx.func(impromptu_host::annotate_contract(
            Func::on(
                POOL_CAPS_NAME,
                [EVENT_STORE_COMMIT_BEFORE],
                move |inp: Input, state: Option<StateFn>| {
                    let cfg = cfg.clone();
                    async move {
                        let Some(sf) = state else {
                            return Ok(Output::default());
                        };
                        cfg.on_before(&inp.event.payload, &sf).await
                    }
                },
            ),
            "Enforce CAS-serialized concurrency caps across active agent Actor nodes and in_progress task nodes.",
            &[EVENT_TRACE_POOL_CAP_REACHED],
            &["swarm.pool.*"],
            &["swarm.pool.*"],
            &["store"],
        ));
        Ok(())
    }
}

impl PoolCaps {
    async fn on_before(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        if self.caps.is_empty() {
            return Ok(Output::default());
        }
        let (_caller, ops) = parse_before_commit(payload)?;
        let projected = project_batch_nodes(&ops, sf).await?;
        if projected.is_empty() {
            return Ok(Output::default());
        }

        let mut out = Output::default();
        for (raw_sel, cap) in &self.caps {
            let terms = parse_selector(raw_sel);
            if terms.is_empty() {
                continue;
            }
            let mut adds = Vec::new();
            let mut removes = Vec::new();
            for (id, proj) in &projected {
                let was = self.matches_prev(proj, &terms);
                let now = self.matches_now(proj, &terms);
                if now && proj.anonymous {
                    return Err(format!(
                        "pool cap '{raw_sel}' requires an explicit node id (anonymous PutNode with id: None is not permitted)"
                    ));
                }
                if !was && now {
                    adds.push(id.clone());
                } else if was && !now {
                    removes.push(id.clone());
                }
            }
            if adds.is_empty() && removes.is_empty() {
                continue;
            }
            let key = Self::state_key(raw_sel);
            let mut st: PoolCountState = read_state_typed(sf, &key).await?.unwrap_or_default();
            for id in &removes {
                st.members.remove(id);
            }
            for id in &adds {
                if !st.members.contains(id) && st.members.len() >= *cap {
                    return Err(format!(
                        "pool cap exceeded for '{raw_sel}': limit {cap} reached (cannot admit '{id}')"
                    ));
                }
                st.members.insert(id.clone());
            }
            let prev_count = st.count;
            st.count = st.members.len();
            out = out.with_state_put(key, json!(st));
            if !adds.is_empty() && st.count == *cap && prev_count < *cap {
                out = out.with_emit(Event::new(
                    EVENT_TRACE_POOL_CAP_REACHED,
                    json!({
                        "selector": raw_sel,
                        "cap": cap,
                        "count": st.count,
                    }),
                ));
            }
        }
        Ok(out)
    }

    fn matches_now(&self, p: &ProjectedNode, terms: &[String]) -> bool {
        if p.deleted {
            return false;
        }
        self.is_counted(&p.tags, &p.body, p.status().as_deref(), terms)
    }

    fn matches_prev(&self, p: &ProjectedNode, terms: &[String]) -> bool {
        if !p.existed {
            return false;
        }
        self.is_counted(&p.prev_tags, &p.prev_body, p.prev_status().as_deref(), terms)
    }

    fn is_counted(
        &self,
        tags: &[String],
        body: &Value,
        status: Option<&str>,
        terms: &[String],
    ) -> bool {
        let is_active_agent = self.count_actors
            && has_tag(tags, TAG_ACTOR)
            && has_tag(tags, TAG_AGENT)
            && !has_tag(tags, TAG_OFFLINE);
        let is_active_task = self.count_tasks
            && has_tag(tags, "task")
            && status == Some("in_progress");
        if !is_active_agent && !is_active_task {
            return false;
        }
        let derived = derived_actor_tags(body);
        terms
            .iter()
            .all(|term| has_tag(tags, term) || derived.iter().any(|d| d == term))
    }
}

fn parse_selector(raw: &str) -> Vec<String> {
    raw.split('+')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

fn derived_actor_tags(body: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(m) = body
        .pointer("/spec/model")
        .or_else(|| body.pointer("/meta/model"))
        .or_else(|| body.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push(format!("model:{}", m.to_ascii_lowercase()));
    }
    if let Some(ch) = body
        .pointer("/meta/channel")
        .or_else(|| body.get("channel"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push(format!("channel:{}", ch.trim_start_matches('#').to_ascii_lowercase()));
    }
    out
}
