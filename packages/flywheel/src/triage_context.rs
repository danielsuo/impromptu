//! Plain-English, bounded decision context for `flywheel_binding` human triage items.
//!
//! Pure projection (zero filesystem, subprocess, or network I/O) owned by `packages/flywheel`
//! so `triage_hot.rs`, `health.rs`, and `shift_left.rs` share one canonical, OSS-pure contract
//! answering *what* an item is, *why* it matters, and *what* it relates to.

mod shift_left;

pub(crate) use shift_left::{
    build_shift_left_dispatch_copy, distill_incident_detail, distill_incident_summary,
    format_shift_left_body_preview, format_shift_left_headline, format_shift_left_task_description,
    is_shareable_flywheel_node, lookup_shift_left_guidance, ShiftLeftHydration,
    MAX_SHIFT_LEFT_REFS_PER_BINDING,
};

use crate::channel::FLYWHEEL_CHANNEL;
use crate::config::{FlywheelConfig, HealthGateMode, HealthSuiteConfig, ShiftLeftConfig};
use crate::health::{HealthViolation, FLYWHEEL_HEALTH_SNAPSHOT_PREFIX};
use crate::shift_left::SHIFT_LEFT_STATE_NODE_ID;
use crate::triage::{title_case_token, FlywheelBinding, SourceItem, SourceItemKind};
use impromptu_core::state::validate_id;
use impromptu_core::state::{StoreBackend, StoreRead, StoreReadResult, MAX_SNAPSHOT_READS};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const MAX_CONTEXT_FINDINGS: usize = 12;
const MAX_CONTEXT_FILE_SCOPES: usize = 12;
const MAX_CONTEXT_RELATED_TASKS: usize = 16;
const MAX_CONTEXT_LINKS: usize = 4;
const MAX_CONTEXT_SUMMARY_CHARS: usize = 240;
const MAX_CONTEXT_FINDING_CHARS: usize = 280;
const MAX_CONTEXT_DETAIL_CHARS: usize = 1_200;
const MAX_HEALTH_SNAPSHOT_READS: usize = 16;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TriageFinding {
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TriageLink {
    pub label: String,
    pub view: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TriageContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_description: Option<String>,
    #[serde(default)]
    pub automated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocks_landing: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_it_matters: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downsides: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caveat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finding_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurrence: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<TriageFinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related_task_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related_links: Vec<TriageLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub re_triage_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accept_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reject_hint: Option<String>,
}

struct GateMeta {
    label: &'static str,
    why: &'static str,
    rec: Option<&'static str>,
    link: Option<(&'static str, &'static str, &'static str)>,
}

const QUOTA_LINK: Option<(&str, &str, &str)> = Some(("Quota & models", "quota", "models"));
const AGENTS_LINK: Option<(&str, &str, &str)> = Some(("Agents", "agents", "swarm"));

fn lookup_suite_meta(suite_id: &str) -> Option<(&'static str, &'static str)> {
    match suite_id {
        "runtime-efficiency" => Some((
            "Runtime Efficiency",
            "Automated audit of recent Store telemetry for KV-cache reuse, token waste, task landing time, and provider quota balance (no LLM calls).",
        )),
        "coordination-axioms" => Some((
            "Coordination Axioms",
            "Automated sweep of pre-commit hook caps, typed Store edges and task DAG links, config ownership, and role prompt and skill budgets (no LLM calls).",
        )),
        "cycle-time-health" => Some((
            "Task Cycle Time",
            "Rolling audit of task execution (first in_progress -> submitted), promotion wait (submitted -> done), and end-to-end cycle time (create -> done), merge-train peel rate, cold re-dispatch ratio, hung LLM turns, and verifier/shell wall share (no LLM calls).",
        )),
        "ui-latency-health" => Some((
            "UI Latency",
            "Read-only HTTP and headless CDP probe of cold/warm Time-to-First-UI-Element, interactive mount, pre-paint blocking awaits/resources, and primary view-transition latency.",
        )),
        "arch-semantic" => Some((
            "Semantic Architecture",
            "Automated check comparing workspace and adapter architecture metrics against ratchet ceilings.",
        )),
        "arch-oss" | "arch-static" => Some((
            "Architecture Gates",
            "Automated check of plugin layering, manifests, shared seams, and code-size ratchets.",
        )),
        "stack-arch" => Some((
            "Adapter Architecture",
            "Automated check of downstream adapter build cycles, export hygiene, and code-size ratchets.",
        )),
        _ => None,
    }
}

fn lookup_gate_meta(rule_id: &str) -> Option<GateMeta> {
    let g = |label, why, rec, link| Some(GateMeta { label, why, rec, link });
    match rule_id {
        "EFF-KV-01" => g(
            "KV-cache hit rate",
            "Low KV-cache reuse forces models to re-read repeated prompt context as uncached tokens, raising latency and quota burn.",
            Some("Check prompt-prefix stability, dynamic tool lists, and mid-session cache busts for the affected role."),
            QUOTA_LINK,
        ),
        "EFF-KV-02" => g(
            "Cache busts",
            "Warm sessions dropping to a cold cache within 5 minutes re-pay full prompt input cost and slow down active turns.",
            Some("Check replica affinity, sticky session routing, and mid-turn tool-list drift."),
            QUOTA_LINK,
        ),
        "EFF-KV-03" => g(
            "Compaction thrash",
            "Frequent context compactions drop working detail, trigger cold cache refills, and can stall long-running agents.",
            Some("Trim oversized tool outputs or split long tasks into smaller slices."),
            AGENTS_LINK,
        ),
        "EFF-KV-04" => g(
            "Rework waste",
            "Uncached tokens spent on retry rounds or abandoned tasks consume quota without landing changes.",
            Some("Tighten pre-dispatch scope checks and catch recurring review failures earlier."),
            None,
        ),
        "EFF-KV-05" => g(
            "Oversized steps",
            "Single model steps sending 30k+ uncached tokens bloat context windows, raise quota burn, and accelerate compaction.",
            Some("Bound tool-output truncation and avoid repeating large file or node payloads."),
            QUOTA_LINK,
        ),
        "EFF-LAND-01" => g(
            "Landing time",
            "Slow tail stages (p90 = slowest 10% of tasks) delay changes reaching main and keep work queued longer.",
            Some("Inspect the slowest tasks and stage waits to find whether queueing, worker turns, review, or promotion is the bottleneck."),
            None,
        ),
        "EFF-LAND-02" => g(
            "Review bounces",
            "High changes-requested rates add extra worker and reviewer rounds, delaying landing and burning rework tokens.",
            Some("Review recent rejection reasons and move repeatable checks into fast pre-review verifiers."),
            None,
        ),
        "EFF-LAND-03" => g(
            "Repeated failures",
            "The same failure pattern recurring across runs wastes retries and usually points to a missing deterministic pre-flight check.",
            Some("Encode a fast deterministic check in verifiers or a pre-dispatch gate."),
            None,
        ),
        "EFF-PROV-01" => g(
            "Provider balance",
            "Concentrating traffic on one model risks rate limits and quota exhaustion while healthy sibling models sit idle.",
            Some("Spread task assignments across healthy sibling slots or quota buckets."),
            QUOTA_LINK,
        ),
        "EFF-PROV-02" => g(
            "Rate limits & retries",
            "HTTP 429 throttling and retry spikes slow active turns and multiply outbound model requests.",
            Some("Shift load toward buckets with headroom or inspect retry backoff and concurrency."),
            QUOTA_LINK,
        ),
        "EFF-PROV-03" => g(
            "Cache-miss latency",
            "Large cold-vs-warm time-to-first-token gaps slow every uncached step, often signaling silent cache eviction before HTTP 429s appear.",
            Some("Check cache TTL, session stickiness, and prompt-prefix churn for this model."),
            QUOTA_LINK,
        ),
        "EFF-PROV-04" => g(
            "Failover cache waste",
            "Switching models or quota buckets mid-session invalidates warm KV caches and spikes uncached token spend.",
            Some("Keep routing sticky per task or session unless the active target is unavailable."),
            QUOTA_LINK,
        ),
        "EFF-PROV-05" => g(
            "Model tier fit",
            "Routing lightweight tasks to frontier models spends scarce high-tier quota when faster, lighter models have headroom.",
            Some("Route lightweight UI, docs, and polish tasks to a medium or fast tier."),
            QUOTA_LINK,
        ),
        "dag-prose-only-parked-reason" => g(
            "Missing dependency links",
            "When blockers are only written in parked text, tasks cannot auto-unblock or show accurate readiness when prerequisites finish.",
            Some("Add typed depends_on edges between tasks and reserve parked/blocked text for human or external waits."),
            None,
        ),
        "axiom-before-commit-cap" => g(
            "Pre-commit hook cap",
            "Extra blocking pre-commit Store hooks slow every write and spread state-machine policy across plugins.",
            Some("Consolidate into an existing commit gate or move side effects out of band."),
            None,
        ),
        "axiom-role-prompt-budget" => g(
            "Role prompt budget",
            "Oversized role prompts repeat on every agent turn, diluting instructions and inflating base token cost.",
            Some("Move detailed procedures into on-demand skills and keep role prompts focused on judgment."),
            None,
        ),
        "axiom-duplicate-toml-namespace" => g(
            "Duplicate config namespace",
            "Splitting one setting across two TOML tables causes silent drift and confusing overrides.",
            Some("Keep each setting in its single canonical TOML table."),
            None,
        ),
        "graph-untyped-edge" => g(
            "Untyped Store edges",
            "Edges without a registered kind break typed graph queries, thread reconstruction, and schema enforcement.",
            Some("Emit a registered typed edge kind and migrate stale stored edges."),
            None,
        ),
        "graph-legacy-edge" => g(
            "Legacy Store edges",
            "Retired edge names force fallback code paths and can hide links from views expecting canonical edge kinds.",
            Some("Replace retired edge names with their canonical registered edge kind."),
            None,
        ),
        "skill-line-budget" => g(
            "Skill size budget",
            "Very long skills consume unnecessary context whenever an agent loads them.",
            Some("Split secondary detail into linked reference files."),
            None,
        ),
        "skill-stale-coordination-rule" => g(
            "Stale skill rule",
            "Outdated coordination instructions in skills steer agents toward retired workflows or rejected writes.",
            Some("Update or remove the stale rule to match current runtime contracts."),
            None,
        ),
        "SEM-ARCH" => g(
            "Architecture scan",
            "A failed or timed-out architecture scan leaves boundary and ratchet regressions unchecked until it completes cleanly.",
            Some("Check why the scan failed or timed out, or re-run the suite in Flywheel."),
            None,
        ),
        "SEM-AXIOM" => g(
            "Coordination axioms",
            "Drift from core coordination rules creates duplicate state, hidden coupling, or missed wakes across plugins.",
            None,
            None,
        ),
        "SEM-RATCHET" | "RATCHET" => g(
            "Ratchet regression",
            "A tracked architecture or quality metric crossed above its allowed ceiling, reversing prior cleanup.",
            Some("Trim the newly introduced regression instead of raising the ratchet baseline."),
            None,
        ),
        "G1" => g("Crate layers", "Direct sibling plugin dependencies couple features that should stay independently toggleable and buildable.", None, None),
        "G2" => g("Plugin manifests", "Missing or incomplete plugin.toml manifests break discovery, capability toggling, and packaging.", None, None),
        "G3" => g("Tool declarations", "Undeclared or colliding tools bypass manifest contracts and can cause ambiguous dispatch.", None, None),
        "G4" => g("Shared edges & tags", "Unowned or legacy graph seams cause plugins to disagree on shared Store state.", None, None),
        "G5" => g("Private state", "Reading another plugin's private state or config creates brittle hidden coupling across upgrades.", None, None),
        "G6" => g("Config ownership", "Config schemas without a canonical section ID cannot be grouped or validated cleanly in Settings.", None, None),
        "G7" => g("Store tables", "Undeclared or unused Store tables drift out of schema ownership and clutter migrations.", None, None),
        "G8" => g("UI manifests", "Hardcoded sibling views or legacy UI manifest keys break clean plugin omission.", None, None),
        "G9" => g("Unused code", "Dead crates and unused public modules add compile time and maintenance weight.", None, None),
        "G10" => g("File & UI size", "Oversized Rust files and UI-server domain code slow builds, reviews, and plugin decoupling.", None, None),
        "G11" => g("Doc sync", "Architecture docs out of sync with live manifests and enums mislead readers and agents.", None, None),
        "EFF-CYC-01" => g(
            "Task execution cycle time p50",
            "Median task execution duration (first in_progress -> submitted, or create -> done on non-train stores) exceeded budget across consecutive runs.",
            Some("Inspect worker turn duration, review/rework bounces, merge-train peels, cold re-dispatches, and verifier wall share."),
            AGENTS_LINK,
        ),
        "EFF-CYC-02" => g(
            "Merge-train peel rate",
            "A high share of submitted changes peeled during stacking or verification, multiplying landing latency.",
            Some("Check overlapping file scopes, tight ratchet ceilings, and flaky pre-submit checks."),
            None,
        ),
        "EFF-CYC-03" => g(
            "Cold re-dispatch ratio",
            "Too many task re-dispatches started fresh instead of resuming warm worker checkpoints.",
            Some("Inspect worker self-aborts, step-cap exits, and resume-first checkpoint reuse."),
            AGENTS_LINK,
        ),
        "EFF-CYC-04" => g(
            "Hung LLM turns",
            "One or more LLM turns exceeded the 300s duration budget across consecutive runs.",
            Some("Check per-turn stream deadlines and slow high-context fallback model routes."),
            QUOTA_LINK,
        ),
        "EFF-CYC-05" => g(
            "Verifier shell wall share",
            "Local verifier and build commands consumed an excessive share of worker shell wall time.",
            Some("Check build-cache hit rates, diff-scoped verifier checks, and repeated full-suite runs."),
            None,
        ),
        "EFF-CYC-06" => g(
            "Verifier wall p90",
            "Tail duration of doctor.sh / pre_push_audit.sh exceeded budget across consecutive runs.",
            Some("Profile slow verifier gates and scope repeated local checks to changed files."),
            None,
        ),
        "EFF-CYC-07" => g(
            "Task promotion wait p50",
            "Median post-submit promotion wait (submitted -> done) exceeded budget across consecutive runs.",
            Some("Inspect PromoteTrain build/canary failures, bisect skips, binary promote cooldown coalescing, and stalled promotion batches."),
            None,
        ),
        "EFF-UI-01" | "EFF-UI-02" => g(
            "UI first-element latency",
            "Time-to-First-UI-Element / FCP exceeded budget across consecutive live CDP probes.",
            Some("Check GET / TTFB, shell/service-worker caching, static #imp-root chrome, and cold JS/CSS weight."),
            None,
        ),
        "EFF-UI-03" => g(
            "UI view-transition p95",
            "Primary view-transition first-paint latency exceeded budget across consecutive live CDP probes.",
            Some("Inspect forced synchronous layouts, style recalculation, and MAX_WARM_FROZEN_VIEWS retention on the slowest view."),
            None,
        ),
        "EFF-UI-04" => g(
            "Pre-paint blocking",
            "Unexpected render-blocking CSS/JS resources (outside canonical zero-FOUC <head> CSS bundles) or pre-paint /api/* awaits completed before the first UI element painted.",
            Some("Defer non-critical stylesheets/scripts, keep <head> CSS limited to canonical shell + active-route bundles, and render shell chrome before awaiting API responses."),
            None,
        ),
        "EFF-UI-05" => g(
            "Pre-paint long tasks",
            "Main-thread long tasks (>50 ms) blocked the browser before interactive workbench mount.",
            Some("Split eager boot bundles and yield or defer heavy initialization past first paint."),
            None,
        ),
        "EFF-UI-06" => g(
            "UI shell 304 cache",
            "GET / conditional If-None-Match revalidation missed 304 (warning) or exceeded its TTFB budget across consecutive live probes.",
            Some("Check shell ETag stability, domain-revision cache keys, and pre-query 304 short-circuiting."),
            None,
        ),
        "EFF-UI-07" => g(
            "Cold first feed message",
            "Time to paint the first feed message on cold load exceeded budget across consecutive live CDP probes.",
            Some("Check boot feed snapshot size, serial /api/read waterfalls, and server-side read contention."),
            None,
        ),
        "EFF-UI-08" => g(
            "Cold boot wire payload",
            "Cold-load JS or /api/* wire bytes exceeded the ceiling across consecutive live CDP probes.",
            Some("Defer inactive plugin bundles and trim boot /api/* responses to the active viewport slice."),
            None,
        ),
        "G12" => g("Adapter boundaries", "Downstream adapter cycles or oversized modules break clean layering and export hygiene.", None, None),
        _ => None,
    }
}

fn non_empty_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn clip_chars(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn collapse_ws(raw: &str, max_chars: usize) -> String {
    clip_chars(&raw.split_whitespace().collect::<Vec<_>>().join(" "), max_chars)
}

fn is_data_source_path(path: &str) -> bool {
    path.contains(".db:")
}

fn is_non_file_path(path: &str) -> bool {
    let p = path.trim();
    p.ends_with('/') || p.contains('*') || p.contains('?') || p.contains('{')
}

pub(crate) fn format_grouped_health_title(
    suite_id: &str,
    rule_id: &str,
    count: usize,
    unique_paths: &BTreeSet<String>,
    first_summary: &str,
) -> String {
    let summary = first_summary.trim();
    let n = unique_paths.len();
    if n == 0 {
        return format!("[health:{suite_id}/{rule_id}] {count} error findings: {summary}");
    }
    let all_sources = unique_paths.iter().all(|p| is_data_source_path(p));
    let span = match (n, all_sources) {
        (1, true) => "in 1 source".to_string(),
        (1, false) => "in 1 file".to_string(),
        (_, true) => format!("across {n} sources"),
        (_, false) => format!("across {n} files"),
    };
    format!("[health:{suite_id}/{rule_id}] {count} error findings {span}: {summary}")
}

pub(crate) fn format_source_display_label(source_name: &str) -> String {
    if let Some(sid) = source_name.strip_prefix("health:") {
        if let Some((label, _)) = lookup_suite_meta(sid) {
            return label.to_string();
        }
        return title_case_token(sid);
    }
    if source_name.eq_ignore_ascii_case("shift_left") {
        return "Shift-left".to_string();
    }
    if source_name.eq_ignore_ascii_case(crate::config::SOURCE_KIND_FEATURE_MAP) {
        return "Feature Map".to_string();
    }
    title_case_token(source_name)
}

fn short_suite_label(suite_id: &str, raw_label: Option<&str>) -> String {
    if let Some((label, _)) = lookup_suite_meta(suite_id) {
        return label.to_string();
    }
    if let Some(lbl) = raw_label.map(str::trim).filter(|s| !s.is_empty() && *s != suite_id) {
        if let Some((base, _)) = lbl.split_once(" (") {
            let b = base.trim();
            if !b.is_empty() && lbl.ends_with(')') {
                return b.to_string();
            }
        }
        return lbl.to_string();
    }
    title_case_token(suite_id)
}

/// Formats a raw `store.db` / `store.db:<scope>` path as a backend-neutral display label
/// (e.g. `store.db:tasks` -> `Store · tasks`), leaving non-`store.db` paths unchanged.
pub(crate) fn humanize_store_path_label(path: &str) -> String {
    let trimmed = path.trim();
    match trimmed {
        "store.db" => "Store".to_string(),
        "store.db:tasks" => "Store · tasks".to_string(),
        "store.db:reviews" => "Store · reviews".to_string(),
        "store.db:events" => "Store · events".to_string(),
        "store.db:models+usage_events" => "Store · models & usage".to_string(),
        "store.db:tasks+usage_events" => "Store · tasks & usage".to_string(),
        "store.db:tasks+models" => "Store · tasks & models".to_string(),
        other => {
            if let Some(scope) = other.strip_prefix("store.db:") {
                let scope = scope.trim();
                if scope.is_empty() {
                    "Store".to_string()
                } else {
                    format!("Store · {}", scope.replace('+', " & ").replace('_', " "))
                }
            } else if other.ends_with("/store.db") {
                "Store".to_string()
            } else {
                other.to_string()
            }
        }
    }
}

fn humanize_scope_path(path: &str, line: Option<u64>) -> String {
    match path {
        "store.db:tasks" => "Recent task history (Store · tasks)".to_string(),
        "store.db:reviews" => "Recent review history (Store · reviews)".to_string(),
        "store.db:events" => "Recent Store events (Store · events)".to_string(),
        "store.db:models+usage_events" => "Model catalog & usage telemetry".to_string(),
        "store.db:tasks+usage_events" => "Task history & usage telemetry".to_string(),
        "store.db:tasks+models" => "Task history & model catalog".to_string(),
        "telemetry.db:usage_events" => "Model usage telemetry (telemetry.db)".to_string(),
        "traces.db:agent_traces" => "Recent agent tool traces (traces.db)".to_string(),
        "ui:boot-waterfall" => "Live UI boot waterfall (CDP probe)".to_string(),
        "ui:transitions" => "Live UI view transitions (CDP probe)".to_string(),
        "ui:shell-cache" => "Live UI shell GET / 304 cache (HTTP probe)".to_string(),
        "ui:cold-first-msg" => "Live UI cold first feed message (CDP probe)".to_string(),
        "ui:boot-payload" => "Live UI cold boot wire payload (CDP probe)".to_string(),
        "ui:live-probe" => "Live UI latency probe".to_string(),
        other => {
            let friendly = humanize_store_path_label(other);
            match line {
                Some(l) if l > 0 => format!("{friendly}:{l}"),
                _ => friendly,
            }
        }
    }
}

fn format_scope_label(file_scopes: &[String], meta_path: Option<&str>, line: Option<u64>) -> Option<String> {
    if file_scopes.len() > 1 {
        let first = humanize_scope_path(&file_scopes[0], None);
        let rest = file_scopes.len() - 1;
        let noun = if file_scopes.iter().any(|p| is_data_source_path(p)) {
            if rest == 1 { "source" } else { "sources" }
        } else if file_scopes.iter().any(|p| is_non_file_path(p)) {
            if rest == 1 { "path" } else { "paths" }
        } else if rest == 1 {
            "file"
        } else {
            "files"
        };
        return Some(format!("{first} + {rest} more {noun}"));
    }
    file_scopes
        .first()
        .map(String::as_str)
        .or(meta_path)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|p| humanize_scope_path(p, line))
}

fn strip_health_title_chrome(title: &str, path: Option<&str>, line: Option<u64>) -> String {
    let mut s = title.trim();
    if s.starts_with("[health:") {
        if let Some(idx) = s.find(']') {
            s = s[idx + 1..].trim();
        }
    }
    if let Some(p) = path.map(str::trim).filter(|p| !p.is_empty()) {
        let friendly = humanize_store_path_label(p);
        for cand in [p, friendly.as_str()] {
            if let Some(l) = line {
                let suff = format!(" ({cand}:{l})");
                if let Some(stripped) = s.strip_suffix(&suff) {
                    return stripped.trim().to_string();
                }
            }
            let suff = format!(" ({cand})");
            if let Some(stripped) = s.strip_suffix(&suff) {
                return stripped.trim().to_string();
            }
        }
    }
    s.to_string()
}

fn is_header_line(line: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "Suite:",
        "Gate:",
        "Severity:",
        "Findings:",
        "Regressions:",
        "Fingerprint:",
        "Location:",
        "Affected findings:",
    ];
    PREFIXES.iter().any(|p| line.starts_with(p))
}

fn parse_health_body(body: &str) -> (Vec<TriageFinding>, Option<String>) {
    let mut findings: Vec<TriageFinding> = Vec::new();
    let mut detail_lines: Vec<&str> = Vec::new();
    let mut in_detail = false;
    for raw in body.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Detail:") {
            in_detail = true;
            let r = rest.trim();
            if !r.is_empty() {
                detail_lines.push(r);
            }
            continue;
        }
        if in_detail {
            detail_lines.push(trimmed);
            continue;
        }
        if is_header_line(trimmed) {
            continue;
        }
        if let Some(bullet) = raw.strip_prefix("- ") {
            let b = bullet.trim();
            if b.starts_with("… and ") || findings.len() >= MAX_CONTEXT_FINDINGS {
                continue;
            }
            let (location, summary) = if let Some(after_tick) = b.strip_prefix('`') {
                if let Some((loc, rest)) = after_tick.split_once("` — ") {
                    (Some(loc.trim().to_string()), rest.trim())
                } else {
                    (None, b)
                }
            } else {
                (None, b)
            };
            findings.push(TriageFinding {
                summary: clip_chars(summary, MAX_CONTEXT_FINDING_CHARS),
                location: location.filter(|s| !s.is_empty()),
                detail: None,
            });
        } else if raw.starts_with("  ") {
            if let Some(last) = findings.last_mut() {
                if last.detail.is_none() {
                    last.detail = Some(clip_chars(trimmed, MAX_CONTEXT_FINDING_CHARS));
                }
            }
        }
    }
    let detail = (!detail_lines.is_empty())
        .then(|| clip_chars(&detail_lines.join("\n"), MAX_CONTEXT_DETAIL_CHARS));
    (findings, detail)
}

fn compact_landing_summary(findings: &[TriageFinding]) -> Option<String> {
    let mut parts = Vec::new();
    for f in findings.iter().take(3) {
        let rest = f.summary.strip_prefix("Landing stage '")?;
        let (stage, after_stage) = rest.split_once("' p90=")?;
        let (p90, after_p90) = after_stage.split_once(" (> ")?;
        let limit = after_p90.split([',', ')']).next()?.trim();
        if stage.is_empty() || p90.is_empty() || limit.is_empty() {
            return None;
        }
        parts.push(format!("{stage} {p90} (>{limit})"));
    }
    (!parts.is_empty()).then(|| format!("p90: {}", parts.join(" · ")))
}

fn has_ratio_over_100(text: &str) -> bool {
    let mut rest = text;
    while let Some(idx) = rest.find("input=") {
        let after = &rest[idx + 6..];
        let tok = after
            .split(|c: char| !c.is_ascii_digit() && c != '/')
            .next()
            .unwrap_or("");
        if let Some((num_s, den_s)) = tok.split_once('/') {
            if let (Ok(num), Ok(den)) = (num_s.parse::<u128>(), den_s.parse::<u128>()) {
                if den > 0 && num > den {
                    return true;
                }
            }
        }
        rest = after;
    }
    false
}

fn is_valid_task_id(tok: &str) -> bool {
    let Some(rest) = tok.strip_prefix("task-") else {
        return false;
    };
    !rest.is_empty()
        && rest.len() <= 48
        && !rest.ends_with('-')
        && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && rest.bytes().any(|b| b.is_ascii_digit())
}

fn scan_task_ids(text: &str, only_first: bool, seen: &mut HashSet<String>, out: &mut Vec<String>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 5 <= bytes.len() && out.len() < MAX_CONTEXT_RELATED_TASKS {
        if &bytes[i..i + 5] == b"task-" {
            let prev_ok = i == 0
                || !matches!(bytes[i - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'/');
            if prev_ok {
                let mut end = i + 5;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'-')
                {
                    end += 1;
                }
                while end > i + 5 && bytes[end - 1] == b'-' {
                    end -= 1;
                }
                let cand = &text[i..end];
                if is_valid_task_id(cand) {
                    if seen.insert(cand.to_string()) {
                        out.push(cand.to_string());
                    }
                    if only_first {
                        return;
                    }
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
}

fn make_link(label: &str, view: &str, plugin: Option<&str>) -> TriageLink {
    TriageLink {
        label: label.to_string(),
        view: view.to_string(),
        params: BTreeMap::new(),
        plugin: plugin.map(str::to_string),
    }
}

fn clean_file_scopes(scopes: &[String]) -> Vec<String> {
    scopes
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .take(MAX_CONTEXT_FILE_SCOPES)
        .map(str::to_string)
        .collect()
}

fn findings_from_snapshot(snap: &Value, binding_id: &str) -> Vec<TriageFinding> {
    let Some(arr) = snap.get("open_violations").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for v in arr {
        if non_empty_str(v, "binding_id") != Some(binding_id) {
            continue;
        }
        let Some(summary) = non_empty_str(v, "summary") else {
            continue;
        };
        let location = non_empty_str(v, "path").map(|p| match v.get("line").and_then(Value::as_u64) {
            Some(l) if l > 0 => format!("{p}:{l}"),
            _ => p.to_string(),
        });
        let detail = non_empty_str(v, "detail").map(|d| clip_chars(d, MAX_CONTEXT_FINDING_CHARS));
        out.push(TriageFinding {
            summary: clip_chars(summary, MAX_CONTEXT_FINDING_CHARS),
            location,
            detail,
        });
        if out.len() >= MAX_CONTEXT_FINDINGS {
            break;
        }
    }
    out
}

fn findings_from_violations(violations: &[&HealthViolation]) -> Vec<TriageFinding> {
    violations
        .iter()
        .take(MAX_CONTEXT_FINDINGS)
        .map(|v| {
            let p = v.path.trim();
            let location = (!p.is_empty()).then(|| match v.line {
                Some(l) if l > 0 => format!("{p}:{l}"),
                _ => p.to_string(),
            });
            let d = v.detail.trim();
            TriageFinding {
                summary: clip_chars(&v.summary, MAX_CONTEXT_FINDING_CHARS),
                location,
                detail: (!d.is_empty()).then(|| clip_chars(d, MAX_CONTEXT_FINDING_CHARS)),
            }
        })
        .collect()
}

fn dedup_shared_finding_detail(findings: &mut [TriageFinding], recommendation: &mut Option<String>) {
    if findings.len() < 2 {
        return;
    }
    let Some(first) = findings[0].detail.clone() else {
        return;
    };
    if findings.iter().all(|f| f.detail.as_deref() == Some(first.as_str())) {
        if recommendation.is_none() {
            *recommendation = Some(first);
        }
        for f in findings {
            f.detail = None;
        }
    }
}

struct ContextInput<'a> {
    binding_id: Option<&'a str>,
    source_name: &'a str,
    source_label_hint: Option<&'a str>,
    item_kind: &'a SourceItemKind,
    trusted: bool,
    is_pending: bool,
    title: &'a str,
    body: &'a str,
    file_scopes: &'a [String],
    priority: i64,
    updated_at_ms: i64,
    execution_id: Option<&'a str>,
    re_triage_reason: Option<String>,
    metadata: &'a Value,
    suite_cfg: Option<&'a HealthSuiteConfig>,
    snapshot: Option<&'a Value>,
    direct_violations: Option<&'a [&'a HealthViolation]>,
    shift_left_cfg: Option<&'a ShiftLeftConfig>,
    shift_left_hydration: Option<&'a ShiftLeftHydration>,
}

fn append_auto_triage_hold_caveat(ctx: &mut TriageContext, hold_reason: Option<String>) {
    let Some(hold) = hold_reason else {
        return;
    };
    match ctx.caveat.as_mut() {
        Some(existing) if !existing.trim().is_empty() => {
            if !existing.contains(&hold) {
                existing.push(' ');
                existing.push_str(&hold);
            }
        }
        _ => ctx.caveat = Some(hold),
    }
}

fn build_context(inp: ContextInput<'_>) -> TriageContext {
    let prio = inp.priority.clamp(0, 4);
    let file_scopes = clean_file_scopes(inp.file_scopes);
    let kind_str = inp.item_kind.as_str();
    let hold_reason = inp
        .is_pending
        .then(|| non_empty_str(inp.metadata, crate::triage::AUTO_TRIAGE_HOLD_REASON_KEY))
        .flatten()
        .map(|r| {
            format!(
                "Held for human review: {}.",
                clip_chars(r.trim_end_matches('.'), 160)
            )
        });

    if kind_str.eq_ignore_ascii_case("health_finding") {
        let mut ctx = build_health_context(inp, prio, file_scopes);
        append_auto_triage_hold_caveat(&mut ctx, hold_reason);
        return ctx;
    }
    if kind_str.eq_ignore_ascii_case("shift_left_ratchet") {
        let mut ctx = shift_left::build_shift_left_context(inp, prio, file_scopes);
        append_auto_triage_hold_caveat(&mut ctx, hold_reason);
        return ctx;
    }

    let kind_label = match inp.item_kind {
        SourceItemKind::Feedback => "Feedback".to_string(),
        SourceItemKind::Issue => "Issue".to_string(),
        SourceItemKind::PullRequest => "Pull request".to_string(),
        SourceItemKind::ChangeList => "Inbound change".to_string(),
        SourceItemKind::Custom(raw)
            if raw.eq_ignore_ascii_case(crate::feature_map::FEATURE_MAP_ITEM_KIND) =>
        {
            "Feature map gap".to_string()
        }
        SourceItemKind::Custom(raw) if raw.eq_ignore_ascii_case("media") => "Media".to_string(),
        SourceItemKind::Custom(raw) => title_case_token(raw),
    };
    let source_label = inp
        .source_label_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format_source_display_label(inp.source_name));
    let is_feature_map = kind_str.eq_ignore_ascii_case(crate::feature_map::FEATURE_MAP_ITEM_KIND);
    let why = if inp.trusted {
        match inp.item_kind {
            SourceItemKind::Feedback => "Submitted feedback awaiting approval before a worker task is queued.",
            SourceItemKind::PullRequest | SourceItemKind::ChangeList => {
                "Inbound change awaiting approval before an agent picks up this revision."
            }
            _ if is_feature_map => {
                "Tracked Feature Map gap or drifted path; auto-resolves once the entry is implemented and verified."
            }
            _ => "Intake item awaiting approval before a worker task is queued.",
        }
    } else {
        "Untrusted external item — no agent runs until you review and accept this exact revision."
    };
    let mut related_links = Vec::new();
    if matches!(inp.item_kind, SourceItemKind::Feedback) {
        if let Some(origin_id) = non_empty_str(inp.metadata, "origin_message_id") {
            let mut params = BTreeMap::new();
            params.insert("thread".to_string(), origin_id.to_string());
            if let Some(ch) = non_empty_str(inp.metadata, "channel") {
                params.insert("channel".to_string(), ch.to_string());
            }
            related_links.push(TriageLink {
                label: "Origin thread".to_string(),
                view: "chat".to_string(),
                params,
                plugin: Some("swarm".to_string()),
            });
        }
    }
    let mut related_task_ids = Vec::new();
    if inp.trusted {
        if let Some(eid) = inp.execution_id.filter(|id| is_valid_task_id(id)) {
            related_task_ids.push(eid.to_string());
        }
    }
    let body_trimmed = inp.body.trim();
    let summary = (!body_trimmed.is_empty() && body_trimmed != inp.title.trim())
        .then(|| collapse_ws(body_trimmed, MAX_CONTEXT_SUMMARY_CHARS));
    let detail = (!body_trimmed.is_empty() && body_trimmed != inp.title.trim())
        .then(|| clip_chars(body_trimmed, MAX_CONTEXT_DETAIL_CHARS));
    let scope_label = format_scope_label(&file_scopes, None, None);

    let recommendation = if is_feature_map {
        non_empty_str(inp.metadata, "manifest_ref").map(|mref| {
            format!(
                "Close the gap or update the verified entry and test pointers at `{mref}`, then re-run the feature_map sweep."
            )
        })
    } else {
        None
    };

    TriageContext {
        kind_label: Some(kind_label),
        source_label: Some(source_label),
        automated: is_feature_map,
        headline: Some(clip_chars(inp.title, MAX_CONTEXT_SUMMARY_CHARS)),
        summary,
        why_it_matters: Some(why.to_string()),
        recommendation,
        scope_label,
        detail,
        file_scopes,
        related_task_ids,
        related_links,
        re_triage_reason: inp.re_triage_reason,
        last_seen_at: (inp.updated_at_ms > 0).then_some(inp.updated_at_ms),
        accept_hint: Some(format!(
            "Creates a P{prio} task in {FLYWHEEL_CHANNEL} and dispatches it for this revision."
        )),
        reject_hint: Some(
            "Closes this item without creating a task (re-opens only if the source revision changes)."
                .to_string(),
        ),
        ..Default::default()
    }
}

fn build_health_context(
    inp: ContextInput<'_>,
    prio: i64,
    file_scopes: Vec<String>,
) -> TriageContext {
    let suite_id = non_empty_str(inp.metadata, "health_suite_id")
        .or_else(|| inp.source_name.strip_prefix("health:"))
        .unwrap_or("health");
    let rule_id = non_empty_str(inp.metadata, "gate_id")
        .or_else(|| non_empty_str(inp.metadata, "rule_id"))
        .unwrap_or(suite_id);
    let raw_suite_label = inp
        .suite_cfg
        .map(HealthSuiteConfig::display_label)
        .or_else(|| inp.snapshot.and_then(|s| non_empty_str(s, "label")));
    let source_label = short_suite_label(suite_id, raw_suite_label);
    let source_description = inp
        .suite_cfg
        .and_then(HealthSuiteConfig::display_description)
        .or_else(|| inp.snapshot.and_then(|s| non_empty_str(s, "description")))
        .or_else(|| lookup_suite_meta(suite_id).map(|(_, d)| d))
        .map(|d| clip_chars(d, MAX_CONTEXT_FINDING_CHARS));
    let gate_mode = inp
        .suite_cfg
        .map(|s| s.gate.as_str())
        .or_else(|| inp.snapshot.and_then(|s| non_empty_str(s, "gate")))
        .unwrap_or("triage");
    let blocks_landing = gate_mode.eq_ignore_ascii_case(HealthGateMode::Blocking.as_str());

    let gate_meta = lookup_gate_meta(rule_id);
    let rule_label = gate_meta
        .as_ref()
        .map(|m| m.label.to_string())
        .unwrap_or_else(|| title_case_token(rule_id));
    let why_it_matters = gate_meta
        .as_ref()
        .map(|m| m.why)
        .unwrap_or("An automated health check flagged an error finding that needs human review before a fix task is queued.")
        .to_string();
    let mut recommendation = gate_meta.as_ref().and_then(|m| m.rec).map(str::to_string);

    let (parsed_findings, parsed_detail) = parse_health_body(inp.body);
    let mut findings = if let Some(vs) = inp.direct_violations {
        findings_from_violations(vs)
    } else if let (Some(snap), Some(bid)) = (inp.snapshot, inp.binding_id) {
        let from_snap = findings_from_snapshot(snap, bid);
        if from_snap.is_empty() { parsed_findings } else { from_snap }
    } else {
        parsed_findings
    };
    dedup_shared_finding_detail(&mut findings, &mut recommendation);

    let meta_count = inp
        .metadata
        .get("finding_count")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    let count = meta_count.unwrap_or_else(|| findings.len().max(1));
    let occurrence = inp.metadata.get("occurrence").and_then(Value::as_u64);
    let severity = non_empty_str(inp.metadata, "severity").map(str::to_string);
    let meta_path = non_empty_str(inp.metadata, "path")
        .or_else(|| file_scopes.first().map(String::as_str));
    let meta_line = inp.metadata.get("line").and_then(Value::as_u64);
    let scope_label = format_scope_label(&file_scopes, meta_path, meta_line);

    let detail = if count <= 1 {
        parsed_detail.or_else(|| findings.first().and_then(|f| f.detail.clone()))
    } else {
        parsed_detail
    };

    let (headline, summary) = if count > 1 {
        let h = match rule_id {
            "EFF-LAND-01" => format!("{count} landing stages over p90 target"),
            "dag-prose-only-parked-reason" => {
                format!("{count} tasks cite blockers without dependency links")
            }
            "RATCHET" | "SEM-RATCHET" => format!("{count} metric ratchet regressions"),
            _ => format!("{count} {} findings", rule_label.to_ascii_lowercase()),
        };
        let s = if rule_id == "EFF-LAND-01" {
            compact_landing_summary(&findings)
        } else {
            None
        }
        .or_else(|| findings.first().map(|f| collapse_ws(&f.summary, MAX_CONTEXT_SUMMARY_CHARS)));
        (h, s)
    } else {
        let h = strip_health_title_chrome(inp.title, meta_path, meta_line);
        (clip_chars(&h, MAX_CONTEXT_SUMMARY_CHARS), None)
    };

    let caveat = if rule_id == "EFF-PROV-01"
        && (detail.as_deref().is_some_and(has_ratio_over_100) || has_ratio_over_100(inp.body))
    {
        Some(
            "Reported share exceeds 100% because an older audit summed one model across providers; re-run Runtime Efficiency in Flywheel before accepting."
                .to_string(),
        )
    } else {
        None
    };

    let mut related_task_ids = Vec::new();
    if inp.trusted {
        let mut seen = HashSet::new();
        if let Some(eid) = inp.execution_id.filter(|id| is_valid_task_id(id)) {
            seen.insert(eid.to_string());
            related_task_ids.push(eid.to_string());
        }
        // Prioritize each finding's primary subject task before cited prerequisites hit the cap.
        for f in &findings {
            scan_task_ids(&f.summary, true, &mut seen, &mut related_task_ids);
        }
        for f in &findings {
            scan_task_ids(&f.summary, false, &mut seen, &mut related_task_ids);
            if let Some(ref d) = f.detail {
                scan_task_ids(d, false, &mut seen, &mut related_task_ids);
            }
        }
        if let Some(ref d) = detail {
            scan_task_ids(d, false, &mut seen, &mut related_task_ids);
        }
        scan_task_ids(inp.title, false, &mut seen, &mut related_task_ids);
        scan_task_ids(inp.body, false, &mut seen, &mut related_task_ids);
    }

    let mut related_links = Vec::new();
    if let Some((label, view, plugin)) = gate_meta.and_then(|m| m.link) {
        related_links.push(make_link(label, view, Some(plugin)));
    }
    related_links.push(make_link("Flywheel health", "flywheel", Some("flywheel")));
    related_links.truncate(MAX_CONTEXT_LINKS);

    let snap_last_run = inp
        .snapshot
        .and_then(|s| s.get("last_run_at_ms"))
        .and_then(Value::as_i64)
        .filter(|&ts| ts > 0);
    let last_seen_at = match (snap_last_run, (inp.updated_at_ms > 0).then_some(inp.updated_at_ms)) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };

    TriageContext {
        kind_label: Some("Health check".to_string()),
        source_label: Some(source_label),
        source_description,
        automated: inp.trusted,
        blocks_landing: Some(blocks_landing),
        rule_id: Some(rule_id.to_string()),
        rule_label: Some(rule_label),
        severity,
        headline: Some(headline),
        summary,
        why_it_matters: Some(why_it_matters),
        recommendation,
        downsides: None,
        caveat,
        scope_label,
        finding_count: Some(count),
        occurrence,
        findings: if count <= 1 { Vec::new() } else { findings },
        detail,
        file_scopes,
        related_task_ids,
        related_links,
        re_triage_reason: inp.re_triage_reason,
        last_seen_at,
        accept_hint: Some(format!(
            "Creates a P{prio} task in {FLYWHEEL_CHANNEL} for a worker to investigate and fix."
        )),
        reject_hint: Some(
            "Closes this occurrence without creating a task; a new card opens only if it clears and returns."
                .to_string(),
        ),
    }
}

/// Bounded Store hydration bundle loaded in one `StoreRead::Snapshot` (`<= MAX_SNAPSHOT_READS`).
#[derive(Clone, Debug, Default)]
pub(crate) struct TriageHydration {
    pub health_snapshots: HashMap<String, Value>,
    pub shift_left: ShiftLeftHydration,
}

/// Attaches a persisted `metadata.triage_context` snapshot onto a newly built `SourceItem`.
pub(crate) fn attach_source_item_context(
    item: &mut SourceItem,
    suite_cfg: Option<&HealthSuiteConfig>,
    violations: Option<&[&HealthViolation]>,
) {
    let ctx = build_context(ContextInput {
        binding_id: None,
        source_name: &item.source_name,
        source_label_hint: None,
        item_kind: &item.item_kind,
        trusted: item.trusted_author,
        is_pending: true,
        title: &item.title,
        body: &item.body,
        file_scopes: &item.file_scopes,
        priority: item.priority,
        updated_at_ms: item.updated_at_ms,
        execution_id: None,
        re_triage_reason: None,
        metadata: &item.metadata,
        suite_cfg,
        snapshot: None,
        direct_violations: violations,
        shift_left_cfg: None,
        shift_left_hydration: None,
    });
    if let (Some(obj), Ok(val)) = (item.metadata.as_object_mut(), serde_json::to_value(ctx)) {
        obj.insert("triage_context".to_string(), val);
    }
}

/// Builds and attaches `metadata.sample_findings` and `metadata.triage_context` onto a newly
/// built `shift_left_ratchet` `SourceItem`, returning the computed [`TriageContext`].
pub(crate) fn attach_shift_left_item_context(
    item: &mut SourceItem,
    cfg: &ShiftLeftConfig,
    hydration: &ShiftLeftHydration,
) -> TriageContext {
    let ctx = build_context(ContextInput {
        binding_id: None,
        source_name: &item.source_name,
        source_label_hint: None,
        item_kind: &item.item_kind,
        trusted: item.trusted_author,
        is_pending: true,
        title: &item.title,
        body: &item.body,
        file_scopes: &item.file_scopes,
        priority: item.priority,
        updated_at_ms: item.updated_at_ms,
        execution_id: None,
        re_triage_reason: None,
        metadata: &item.metadata,
        suite_cfg: None,
        snapshot: None,
        direct_violations: None,
        shift_left_cfg: Some(cfg),
        shift_left_hydration: Some(hydration),
    });
    if let Some(obj) = item.metadata.as_object_mut() {
        if !ctx.findings.is_empty() {
            if let Ok(fval) = serde_json::to_value(&ctx.findings) {
                obj.insert("sample_findings".to_string(), fval);
            }
        }
        if let Ok(val) = serde_json::to_value(&ctx) {
            obj.insert("triage_context".to_string(), val);
        }
    }
    ctx
}

/// Canonical evaluate-first acceptance criteria (`<= 4` concise bullets) for dispatched
/// `health_finding` tasks.
pub(crate) fn health_finding_task_acceptance() -> Vec<String> {
    vec![
        "Verify whether the reported health finding is real, still reproducible in the current workspace, and worth fixing (do not blindly patch stale or noisy telemetry).".to_string(),
        "If the finding is stale, already fixed, duplicate, or unwarranted, close with resolution=\"no_code\", \"already_shipped\", or \"duplicate\" and concrete evidence.".to_string(),
        "If fixing would require editing protected roots (core/, imp/), *_ratchet.toml baselines, clients/web/tests/invariants*, or a high-risk trade-off, escalate via task_decide instead of editing; otherwise ship the smallest verified fix and passing tests.".to_string(),
    ]
}

/// Builds plain-English, evaluate-first `(title, description, acceptance)` copy when dispatching
/// a `health_finding` binding.
pub(crate) fn build_health_finding_dispatch_copy(
    binding: &FlywheelBinding,
    ctx: &TriageContext,
) -> (String, String, Vec<String>) {
    let title = ctx
        .headline
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| binding.title.clone());
    let mut lines = Vec::new();
    match (ctx.source_label.as_deref(), ctx.rule_id.as_deref()) {
        (Some(src), Some(rule)) => lines.push(format!("Health check: {src} (`{rule}`)")),
        (Some(src), None) => lines.push(format!("Health check: {src}")),
        (None, Some(rule)) => lines.push(format!("Health rule: `{rule}`")),
        (None, None) => {}
    }
    if let Some(ref why) = ctx.why_it_matters {
        lines.push(format!("Why it matters: {why}"));
    }
    if let Some(ref summary) = ctx.summary {
        lines.push(format!("Summary: {summary}"));
    }
    if !ctx.findings.is_empty() {
        lines.push("Observed findings:".to_string());
        for f in &ctx.findings {
            let loc = f
                .location
                .as_deref()
                .map_or_else(String::new, |l| format!(" [`{l}`]"));
            lines.push(format!("- {}{loc}", f.summary));
            if let Some(ref d) = f.detail {
                for ln in d.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    lines.push(format!("  {ln}"));
                }
            }
        }
    }
    if let Some(ref det) = ctx.detail {
        lines.push(format!("Detail: {det}"));
    }
    if let Some(ref rec) = ctx.recommendation {
        lines.push(format!("Suggested direction: {rec}"));
    }
    if let Some(ref cav) = ctx.caveat {
        lines.push(format!("Note: {cav}"));
    }
    if binding.trusted_author && !ctx.related_task_ids.is_empty() {
        lines.push(format!("Related tasks: {}", ctx.related_task_ids.join(", ")));
    }
    let description = if lines.is_empty() {
        binding.body.clone()
    } else {
        lines.join("\n")
    };
    (title, description, health_finding_task_acceptance())
}

/// Builds bounded read-time [`TriageContext`] for a persisted [`FlywheelBinding`].
pub(crate) fn build_binding_triage_context(
    binding: &FlywheelBinding,
    source_label: &str,
    re_triage_reason: Option<String>,
    config: Option<&FlywheelConfig>,
    hydration: Option<&TriageHydration>,
) -> TriageContext {
    let suite_id = non_empty_str(&binding.metadata, "health_suite_id")
        .or_else(|| binding.source_name.strip_prefix("health:"));
    let suite_cfg = config.and_then(|cfg| {
        let sid = suite_id?;
        cfg.health.suites.iter().find(|s| s.id == sid)
    });
    let snapshot = hydration.and_then(|h| h.health_snapshots.get(suite_id?));
    build_context(ContextInput {
        binding_id: Some(&binding.binding_id),
        source_name: &binding.source_name,
        source_label_hint: Some(source_label),
        item_kind: &binding.item_kind,
        trusted: binding.trusted_author,
        is_pending: matches!(binding.triage_state, crate::triage::TriageState::Pending { .. }),
        title: &binding.title,
        body: &binding.body,
        file_scopes: &binding.file_scopes,
        priority: binding.priority,
        updated_at_ms: binding.updated_at_ms,
        execution_id: binding.execution_id.as_deref(),
        re_triage_reason,
        metadata: &binding.metadata,
        suite_cfg,
        snapshot,
        direct_violations: None,
        shift_left_cfg: config.map(|c| &c.shift_left),
        shift_left_hydration: hydration.map(|h| &h.shift_left),
    })
}

enum HydrationSlot {
    HealthSnapshot(String),
    ShiftLeftLedger,
    ShiftLeftTask(String),
    ShiftLeftReview(String),
}

/// Loads referenced health snapshots plus trusted `shift_left_ratchet` ledger, task, and review
/// nodes in a single bounded `StoreRead::Snapshot` call (`<= MAX_SNAPSHOT_READS`).
pub(crate) fn load_triage_hydration_for_bindings(
    store: &dyn StoreBackend,
    bindings: &[&FlywheelBinding],
) -> TriageHydration {
    let mut slots: Vec<(HydrationSlot, String)> = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut suite_ids = BTreeSet::new();
    let mut has_trusted_shift_left = false;

    for b in bindings {
        let kind = b.item_kind.as_str();
        if kind.eq_ignore_ascii_case("health_finding") {
            if let Some(sid) = non_empty_str(&b.metadata, "health_suite_id")
                .or_else(|| b.source_name.strip_prefix("health:"))
            {
                if suite_ids.len() < MAX_HEALTH_SNAPSHOT_READS {
                    suite_ids.insert(sid.to_string());
                }
            }
        } else if b.trusted_author && kind.eq_ignore_ascii_case("shift_left_ratchet") {
            has_trusted_shift_left = true;
        }
    }

    for sid in suite_ids {
        let nid = format!("{FLYWHEEL_HEALTH_SNAPSHOT_PREFIX}{sid}");
        if slots.len() < MAX_SNAPSHOT_READS
            && validate_id("health_snapshot", &nid).is_ok()
            && seen_ids.insert(nid.clone())
        {
            slots.push((HydrationSlot::HealthSnapshot(sid), nid));
        }
    }

    if has_trusted_shift_left
        && slots.len() < MAX_SNAPSHOT_READS
        && seen_ids.insert(SHIFT_LEFT_STATE_NODE_ID.to_string())
    {
        slots.push((
            HydrationSlot::ShiftLeftLedger,
            SHIFT_LEFT_STATE_NODE_ID.to_string(),
        ));
    }

    if has_trusted_shift_left {
        for b in bindings {
            if slots.len() >= MAX_SNAPSHOT_READS {
                break;
            }
            if !b.trusted_author || !b.item_kind.as_str().eq_ignore_ascii_case("shift_left_ratchet")
            {
                continue;
            }
            // Read task IDs before review IDs so private/mismatched-channel tasks are always
            // recorded in `blocked_task_ids` before their linked reviews enter the snapshot budget.
            for tid in shift_left::collect_valid_meta_ids(
                &b.metadata,
                "sample_task_ids",
                MAX_SHIFT_LEFT_REFS_PER_BINDING,
            ) {
                if slots.len() >= MAX_SNAPSHOT_READS {
                    break;
                }
                if seen_ids.insert(tid.clone()) {
                    slots.push((HydrationSlot::ShiftLeftTask(tid.clone()), tid));
                }
            }
            for rid in shift_left::collect_valid_meta_ids(
                &b.metadata,
                "sample_review_ids",
                MAX_SHIFT_LEFT_REFS_PER_BINDING,
            ) {
                if slots.len() >= MAX_SNAPSHOT_READS {
                    break;
                }
                if seen_ids.insert(rid.clone()) {
                    slots.push((HydrationSlot::ShiftLeftReview(rid.clone()), rid));
                }
            }
        }
    }

    let mut out = TriageHydration::default();
    if slots.is_empty() {
        return out;
    }
    let reads = slots
        .iter()
        .map(|(_, id)| StoreRead::Node { id: id.clone() })
        .collect();
    if let Ok(StoreReadResult::Snapshot(snap)) = store.read(StoreRead::Snapshot { reads }) {
        for ((slot, _), res) in slots.into_iter().zip(snap.results) {
            let StoreReadResult::Node(Some(node)) = res else {
                continue;
            };
            match slot {
                HydrationSlot::HealthSnapshot(sid) => {
                    if !node.deleted {
                        out.health_snapshots.insert(sid, node.body);
                    }
                }
                HydrationSlot::ShiftLeftLedger => out.shift_left.ingest_ledger_node(&node),
                HydrationSlot::ShiftLeftTask(tid) => out.shift_left.ingest_task_node(&tid, &node),
                HydrationSlot::ShiftLeftReview(rid) => {
                    out.shift_left.ingest_review_node(&rid, &node);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycle_time_guidance_covers_eff_cyc_01_and_eff_cyc_07() {
        let cyc01 = lookup_gate_meta("EFF-CYC-01").expect("EFF-CYC-01 guidance");
        assert!(!cyc01.label.trim().is_empty());
        assert!(cyc01.why.contains("first in_progress -> submitted"));
        assert!(cyc01.rec.is_some_and(|r| !r.trim().is_empty()));

        let cyc07 = lookup_gate_meta("EFF-CYC-07").expect("EFF-CYC-07 guidance");
        assert!(!cyc07.label.trim().is_empty());
        assert!(cyc07.why.contains("submitted -> done"));
        assert!(cyc07.rec.is_some_and(|r| !r.trim().is_empty()));

        let (suite_label, suite_desc) =
            lookup_suite_meta("cycle-time-health").expect("cycle-time-health suite meta");
        assert!(!suite_label.trim().is_empty());
        assert!(suite_desc.contains("submitted -> done"));
    }
}
