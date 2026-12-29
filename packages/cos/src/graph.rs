//! Pure reducible-graph dominator validator for `cos.toml` loop step graphs.
//!
//! Enforces `1..=16` steps, unique `^[a-z][a-z0-9_]{0,31}$` step IDs, valid
//! `entry` (never `actuate_draft`), full reachability from `entry`, no dead-end
//! steps, termination/standing-exit safety, reducibility (every DFS back-edge
//! `u -> v` targets a `loop_header` step `v` that strictly dominates `u`), and
//! natural-loop nesting depth `<= 2`.

use crate::manifest::{is_valid_cos_id, LoopCardinality, LoopDef, LoopStep};
use crate::{
    CosError, CosErrorCode, MAX_LOOP_NESTING_DEPTH, MAX_STEPS_PER_LOOP, STANDING_MIN_COOLDOWN_MS,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Classification of a declared `allowed_next` edge in a validated reducible graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeClass {
    /// Tree, forward, or cross edge within the acyclic iteration DAG.
    Forward,
    /// Guarded back-edge to a strictly dominating `loop_header` step.
    BackEdge,
}

/// Deterministic analysis output for a validated reducible loop step graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedLoopGraph {
    pub entry: String,
    /// Dominator set for each step ID (includes the step itself).
    pub dominators: BTreeMap<String, BTreeSet<String>>,
    /// Edge classification keyed by `(from_step, to_step)`.
    pub edges: BTreeMap<(String, String), EdgeClass>,
    /// Natural loop membership keyed by each active `loop_header` step ID.
    pub natural_loops: BTreeMap<String, BTreeSet<String>>,
    /// Maximum number of enclosing natural loops for any step (`0..=2`).
    pub max_nesting_depth: usize,
}

impl ValidatedLoopGraph {
    /// Returns the classification of `(from, to)`, or `None` if undeclared.
    pub fn classify_edge(&self, from: &str, to: &str) -> Option<EdgeClass> {
        self.edges.get(&(from.to_string(), to.to_string())).copied()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VisitColor {
    White,
    Gray,
    Black,
}

struct DfsCtx<'a> {
    steps: &'a [LoopStep],
    succs: &'a [Vec<usize>],
    dom: &'a [u32],
    prefix: &'a str,
    color: Vec<VisitColor>,
    edges: BTreeMap<(String, String), EdgeClass>,
    back_sources: Vec<Vec<usize>>,
}

impl DfsCtx<'_> {
    fn visit(&mut self, u: usize) -> Result<(), CosError> {
        self.color[u] = VisitColor::Gray;
        for &v in &self.succs[u] {
            let from_id = self.steps[u].id();
            let to_id = self.steps[v].id();
            match self.color[v] {
                VisitColor::Gray => {
                    let field = format!("{}.steps[{u}].allowed_next", self.prefix);
                    if u == v {
                        return Err(CosError::at(
                            CosErrorCode::InvalidBackEdge,
                            field,
                            format!(
                                "self-loop back-edge '{from_id}' -> '{to_id}' is forbidden; back-edges must target a strictly dominating loop_header"
                            ),
                        ));
                    }
                    if (self.dom[u] & (1u32 << v)) == 0 {
                        return Err(CosError::at(
                            CosErrorCode::IrreducibleGraph,
                            field,
                            format!(
                                "irreducible back-edge '{from_id}' -> '{to_id}': target '{to_id}' does not strictly dominate '{from_id}'"
                            ),
                        ));
                    }
                    if !self.steps[v].loop_header() {
                        return Err(CosError::at(
                            CosErrorCode::InvalidBackEdge,
                            field,
                            format!(
                                "back-edge '{from_id}' -> '{to_id}' targets a step without loop_header = true"
                            ),
                        ));
                    }
                    self.edges.insert(
                        (from_id.to_string(), to_id.to_string()),
                        EdgeClass::BackEdge,
                    );
                    self.back_sources[v].push(u);
                }
                VisitColor::White => {
                    self.edges
                        .insert((from_id.to_string(), to_id.to_string()), EdgeClass::Forward);
                    self.visit(v)?;
                }
                VisitColor::Black => {
                    self.edges
                        .insert((from_id.to_string(), to_id.to_string()), EdgeClass::Forward);
                }
            }
        }
        self.color[u] = VisitColor::Black;
        Ok(())
    }
}

/// Validates the step graph of `lp` and returns its dominators, edge
/// classifications, natural loops, and maximum nesting depth.
pub fn validate_loop_graph(lp: &LoopDef, prefix: &str) -> Result<ValidatedLoopGraph, CosError> {
    let n = lp.steps.len();
    if n == 0 || n > MAX_STEPS_PER_LOOP {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            format!("{prefix}.steps"),
            format!(
                "loop '{}' must declare 1..={MAX_STEPS_PER_LOOP} steps (got {n})",
                lp.id
            ),
        ));
    }

    let mut id_to_idx: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, step) in lp.steps.iter().enumerate() {
        let id = step.id();
        if !is_valid_cos_id(id) {
            return Err(CosError::at(
                CosErrorCode::InvalidField,
                format!("{prefix}.steps[{idx}].id"),
                format!("invalid step id '{id}' (expected ^[a-z][a-z0-9_]{{0,31}}$)"),
            ));
        }
        if id_to_idx.insert(id, idx).is_some() {
            return Err(CosError::at(
                CosErrorCode::DuplicateId,
                format!("{prefix}.steps[{idx}].id"),
                format!("duplicate step id '{id}' in loop '{}'", lp.id),
            ));
        }
    }

    let Some(&entry_idx) = id_to_idx.get(lp.entry.as_str()) else {
        return Err(CosError::at(
            CosErrorCode::DanglingRef,
            format!("{prefix}.entry"),
            format!(
                "entry step '{}' does not exist in loop '{}'",
                lp.entry, lp.id
            ),
        ));
    };
    if lp.steps[entry_idx].is_actuate_draft() {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            format!("{prefix}.entry"),
            format!(
                "entry step '{}' cannot have kind = \"actuate_draft\" (must follow a prior human-approved pause)",
                lp.entry
            ),
        ));
    }

    let mut succs: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (u, step) in lp.steps.iter().enumerate() {
        let mut seen = BTreeSet::new();
        for target in step.allowed_next() {
            let Some(&v) = id_to_idx.get(target.as_str()) else {
                return Err(CosError::at(
                    CosErrorCode::DanglingRef,
                    format!("{prefix}.steps[{u}].allowed_next"),
                    format!(
                        "step '{}' references unknown target step '{target}' in loop '{}'",
                        step.id(),
                        lp.id
                    ),
                ));
            };
            if !seen.insert(v) {
                return Err(CosError::at(
                    CosErrorCode::DuplicateId,
                    format!("{prefix}.steps[{u}].allowed_next"),
                    format!(
                        "step '{}' lists duplicate target step '{target}'",
                        step.id()
                    ),
                ));
            }
            succs[u].push(v);
            preds[v].push(u);
        }
        if succs[u].is_empty() && !step.allow_done() {
            return Err(CosError::at(
                CosErrorCode::NoExit,
                format!("{prefix}.steps[{u}]"),
                format!(
                    "step '{}' has empty allowed_next and allow_done = false (dead-end step)",
                    step.id()
                ),
            ));
        }
        // Sort outgoing edges by target step ID so DFS traversal and error
        // reporting stay deterministic even when `allowed_next` is reordered.
        succs[u].sort_by(|&a, &b| lp.steps[a].id().cmp(lp.steps[b].id()));
    }

    // Reachability from `entry` (u32 bitmask avoids shift overflow at n == 16).
    let mut reachable = 1u32 << entry_idx;
    let mut stack = vec![entry_idx];
    while let Some(u) = stack.pop() {
        for &v in &succs[u] {
            if (reachable & (1u32 << v)) == 0 {
                reachable |= 1u32 << v;
                stack.push(v);
            }
        }
    }
    for (id, &idx) in &id_to_idx {
        if (reachable & (1u32 << idx)) == 0 {
            return Err(CosError::at(
                CosErrorCode::UnreachableStep,
                format!("{prefix}.steps[{idx}]"),
                format!(
                    "step '{id}' is unreachable from entry '{}' in loop '{}'",
                    lp.entry, lp.id
                ),
            ));
        }
    }

    // Every step is reachable, so any `allow_done` step has a path from `entry`.
    let has_done = lp.steps.iter().any(LoopStep::allow_done);
    let has_wait = lp.steps.iter().any(LoopStep::is_wait);
    let standing_ok = lp.cardinality == LoopCardinality::SingletonPerScope
        && (has_wait || lp.min_cooldown_ms >= STANDING_MIN_COOLDOWN_MS);
    if !has_done && !standing_ok {
        return Err(CosError::at(
            CosErrorCode::NoExit,
            format!("{prefix}.steps"),
            format!(
                "loop '{}' must have at least one step with allow_done = true (or be singleton_per_scope with a wait step or min_cooldown_ms >= {STANDING_MIN_COOLDOWN_MS})",
                lp.id
            ),
        ));
    }

    // Iterative fixed-point dominators over the fully reachable flowgraph.
    let all_mask = (1u32 << n) - 1;
    let mut dom = vec![all_mask; n];
    dom[entry_idx] = 1u32 << entry_idx;
    let mut changed = true;
    while changed {
        changed = false;
        for i in 0..n {
            if i == entry_idx {
                continue;
            }
            let mut next = all_mask;
            for &p in &preds[i] {
                next &= dom[p];
            }
            next |= 1u32 << i;
            if next != dom[i] {
                dom[i] = next;
                changed = true;
            }
        }
    }

    // By Hecht-Ullman, a reachable flowgraph is reducible iff every DFS
    // retreating edge `u -> v` satisfies `v in dom(u)`.
    let mut dfs = DfsCtx {
        steps: &lp.steps,
        succs: &succs,
        dom: &dom,
        prefix,
        color: vec![VisitColor::White; n],
        edges: BTreeMap::new(),
        back_sources: vec![Vec::new(); n],
    };
    dfs.visit(entry_idx)?;

    // Compute natural loops per active header and verify nesting depth <= 2.
    let mut depth = vec![0usize; n];
    let mut natural_loops = BTreeMap::new();
    for (h, sources) in dfs.back_sources.iter().enumerate() {
        if sources.is_empty() {
            continue;
        }
        let mut loop_mask = 1u32 << h;
        let mut work = Vec::new();
        for &src in sources {
            if (loop_mask & (1u32 << src)) == 0 {
                loop_mask |= 1u32 << src;
                work.push(src);
            }
        }
        while let Some(x) = work.pop() {
            for &p in &preds[x] {
                if (loop_mask & (1u32 << p)) == 0 {
                    loop_mask |= 1u32 << p;
                    work.push(p);
                }
            }
        }
        let mut members = BTreeSet::new();
        for (i, d) in depth.iter_mut().enumerate() {
            if (loop_mask & (1u32 << i)) != 0 {
                *d += 1;
                members.insert(lp.steps[i].id().to_string());
            }
        }
        natural_loops.insert(lp.steps[h].id().to_string(), members);
    }

    let max_nesting_depth = depth.iter().copied().max().unwrap_or(0);
    if max_nesting_depth > MAX_LOOP_NESTING_DEPTH {
        if let Some((deepest_id, &deepest_idx)) = id_to_idx
            .iter()
            .find(|(_, &idx)| depth[idx] == max_nesting_depth)
        {
            return Err(CosError::at(
                CosErrorCode::NestingDepthExceeded,
                format!("{prefix}.steps[{deepest_idx}]"),
                format!(
                    "loop '{}' nesting depth {max_nesting_depth} at step '{deepest_id}' exceeds maximum {MAX_LOOP_NESTING_DEPTH}",
                    lp.id
                ),
            ));
        }
    }

    let mut dominators = BTreeMap::new();
    for (i, &mask) in dom.iter().enumerate() {
        let mut set = BTreeSet::new();
        for (j, step) in lp.steps.iter().enumerate() {
            if (mask & (1u32 << j)) != 0 {
                set.insert(step.id().to_string());
            }
        }
        dominators.insert(lp.steps[i].id().to_string(), set);
    }

    Ok(ValidatedLoopGraph {
        entry: lp.entry.clone(),
        dominators,
        edges: dfs.edges,
        natural_loops,
        max_nesting_depth,
    })
}
