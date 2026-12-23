//! Query AST parsing, facet matching, and model/slot/constraint metadata index for usage views.

use crate::events::UsageEvent;
use crate::rollups_store::UsageRollupRow;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UsageGroupBy {
    #[default]
    Agent,
    Source,
    Model,
    Bucket,
    Slot,
    Endpoint,
    TokenType,
    TokenJob,
    Provider,
    Role,
    Host,
    ContextTier,
    ServiceTier,
    RollupGroup,
}

impl UsageGroupBy {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(Self::Agent);
        };
        match s.to_ascii_lowercase().as_str() {
            "agent" => Ok(Self::Agent),
            "source" | "sources" => Ok(Self::Source),
            "model" => Ok(Self::Model),
            "bucket" | "pool" => Ok(Self::Bucket),
            "slot" => Ok(Self::Slot),
            "endpoint" | "surface" => Ok(Self::Endpoint),
            "token_type" | "tokens" => Ok(Self::TokenType),
            "token_job" | "job" => Ok(Self::TokenJob),
            "provider" => Ok(Self::Provider),
            "role" => Ok(Self::Role),
            "host" => Ok(Self::Host),
            "context_tier" => Ok(Self::ContextTier),
            "service_tier" => Ok(Self::ServiceTier),
            "rollup_group" => Ok(Self::RollupGroup),
            other => Err(format!(
                "invalid group_by '{other}'; expected agent, source, model, bucket, slot, endpoint, token_type, token_job, provider, role, host, context_tier, service_tier, or rollup_group"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Source => "source",
            Self::Model => "model",
            Self::Bucket => "bucket",
            Self::Slot => "slot",
            Self::Endpoint => "endpoint",
            Self::TokenType => "token_type",
            Self::TokenJob => "token_job",
            Self::Provider => "provider",
            Self::Role => "role",
            Self::Host => "host",
            Self::ContextTier => "context_tier",
            Self::ServiceTier => "service_tier",
            Self::RollupGroup => "rollup_group",
        }
    }
}

#[derive(Default)]
pub struct ModelMetaLookup {
    pub slots: HashMap<String, String>,
    pub buckets: HashMap<String, String>,
    pub model_constraints: HashMap<String, Vec<String>>,
    pub bucket_constraints: HashMap<String, Vec<String>>,
}

pub fn has_guardrail_signals(v: Option<&Value>) -> bool {
    let Some(gb) = v.and_then(Value::as_object) else {
        return false;
    };
    gb.get("bounds").is_some_and(|x| !x.is_null())
        || gb.get("series_24h").and_then(Value::as_array).is_some_and(|a| !a.is_empty())
        || gb.get("slot_id").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
}

/// Extracts distinct compositional [`crate::events::QuotaConstraint`] `kind` tags for a model and
/// its associated [`crate::events::QuotaProfile`].
pub fn extract_constraint_kinds(model: Option<&Value>, profile: Option<&Value>) -> Vec<String> {
    fn push(out: &mut Vec<String>, k: &str) {
        let s = k.trim();
        if !s.is_empty() && !out.iter().any(|existing| existing == s) {
            out.push(s.to_string());
        }
    }
    let mut out: Vec<String> = Vec::new();
    if let Some(arr) = profile.and_then(|p| p.get("constraints")).and_then(Value::as_array) {
        for c in arr {
            if let Some(kind) = c.get("kind").and_then(Value::as_str) {
                push(&mut out, kind);
            }
        }
    }
    if let Some(m) = model {
        let m_meta = m.get("meta");
        let gb =
            m.get("guardrail_bounds").or_else(|| m_meta.and_then(|mm| mm.get("guardrail_bounds")));
        if has_guardrail_signals(gb) {
            push(&mut out, "shared_pool_guardrail");
        }
        if out.is_empty() {
            let unthrottled = profile
                .and_then(|p| p.get("sharing_scope"))
                .and_then(Value::as_str)
                .is_some_and(|s| s == "unmetered")
                || m.get("no_limit")
                    .or_else(|| m_meta.and_then(|mm| mm.get("no_limit")))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            if unthrottled {
                push(&mut out, "unmetered");
            } else if m
                .get("quota_pct")
                .or_else(|| m_meta.and_then(|mm| mm.get("quota_pct")))
                .is_some_and(|x| !x.is_null())
            {
                push(&mut out, "rolling_budget");
            } else if m
                .get("aggregate_capacity_429_pct")
                .or_else(|| m_meta.and_then(|mm| mm.get("aggregate_capacity_429_pct")))
                .and_then(Value::as_f64)
                .is_some_and(|v| v > 0.0)
            {
                push(&mut out, "rate_limit");
            }
        }
    } else if out.is_empty()
        && profile
            .and_then(|p| p.get("sharing_scope"))
            .and_then(Value::as_str)
            .is_some_and(|s| s == "unmetered")
    {
        push(&mut out, "unmetered");
    }
    out.sort();
    out
}

pub fn model_bucket_key(m: &Value) -> Option<String> {
    m.get("bucket_key")
        .and_then(Value::as_str)
        .or_else(|| m.get("meta").and_then(|meta| meta.get("bucket_key")).and_then(Value::as_str))
        .or_else(|| m.get("bucket_id").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

impl ModelMetaLookup {
    pub fn from_models_and_profiles(models: &[Value], quota_profiles: &[Value]) -> Self {
        let mut out = Self::default();
        let mut profile_map: HashMap<String, &Value> = HashMap::new();
        for p in quota_profiles {
            if let Some(bk) = p
                .get("bucket_key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                profile_map.insert(bk.to_string(), p);
                out.bucket_constraints
                    .insert(bk.to_string(), extract_constraint_kinds(None, Some(p)));
            }
        }
        let mut guardrail_slots: HashSet<String> = HashSet::new();
        for m in models {
            let slot = m
                .get("slot_family")
                .and_then(Value::as_str)
                .or_else(|| {
                    m.get("meta").and_then(|meta| meta.get("slot_family")).and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let gb = m
                .get("guardrail_bounds")
                .or_else(|| m.get("meta").and_then(|meta| meta.get("guardrail_bounds")));
            if let Some(s) = slot {
                if has_guardrail_signals(gb) {
                    guardrail_slots.insert(s.to_string());
                }
            }
        }
        for m in models {
            let slot = m
                .get("slot_family")
                .and_then(Value::as_str)
                .or_else(|| {
                    m.get("meta").and_then(|meta| meta.get("slot_family")).and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let bucket = model_bucket_key(m);
            let profile_val = bucket.as_deref().and_then(|bk| profile_map.get(bk).copied());
            let mut constraints = extract_constraint_kinds(Some(m), profile_val);
            if slot.as_ref().is_some_and(|s| guardrail_slots.contains(s))
                && !constraints.iter().any(|c| c == "shared_pool_guardrail")
            {
                constraints.push("shared_pool_guardrail".to_string());
                constraints.sort();
            }
            let mut keys: Vec<String> = Vec::new();
            for k in ["id", "slug", "display_name"] {
                if let Some(v) =
                    m.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
                {
                    keys.push(v.to_string());
                    if let Some((_, bare)) = v.split_once(':') {
                        keys.push(bare.to_string());
                    }
                }
            }
            for arr in [
                m.get("aliases").and_then(Value::as_array),
                m.get("meta").and_then(|meta| meta.get("aliases")).and_then(Value::as_array),
            ]
            .into_iter()
            .flatten()
            {
                for a in
                    arr.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
                {
                    keys.push(a.to_string());
                }
            }
            for k in keys {
                if let Some(ref s) = slot {
                    out.slots.entry(k.clone()).or_insert_with(|| s.clone());
                }
                if let Some(ref b) = bucket {
                    out.buckets.entry(k.clone()).or_insert_with(|| b.clone());
                }
                out.model_constraints.entry(k).or_insert_with(|| constraints.clone());
            }
        }
        out
    }

    pub fn slot_for(&self, model: &str) -> Option<&str> {
        self.slots
            .get(model)
            .or_else(|| model.split_once(':').and_then(|(_, bare)| self.slots.get(bare)))
            .map(String::as_str)
    }

    pub fn bucket_for(&self, model: &str) -> Option<&str> {
        self.buckets
            .get(model)
            .or_else(|| model.split_once(':').and_then(|(_, bare)| self.buckets.get(bare)))
            .map(String::as_str)
    }

    pub fn constraints_for(&self, model: &str, bucket: &str) -> &[String] {
        self.model_constraints
            .get(model)
            .or_else(|| {
                model.split_once(':').and_then(|(_, bare)| self.model_constraints.get(bare))
            })
            .or_else(|| self.bucket_constraints.get(bucket))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

pub fn split_csv_terms(raw: Option<&str>) -> Vec<String> {
    raw.map(|s| s.split(',').map(str::trim).filter(|v| !v.is_empty()).map(str::to_string).collect())
        .unwrap_or_default()
}

pub fn model_filter_matches(candidate: &str, filter: &str) -> bool {
    let c = candidate.trim();
    let f = filter.trim();
    if c.eq_ignore_ascii_case(f) {
        return true;
    }
    if !f.contains(':') {
        if let Some((_, bare)) = c.split_once(':') {
            return bare.eq_ignore_ascii_case(f);
        }
    }
    false
}

pub fn record_bucket<'a>(r: &'a UsageEvent, model: &str, lookup: &'a ModelMetaLookup) -> &'a str {
    let b = r.target.bucket_key.trim();
    if !b.is_empty() {
        return b;
    }
    lookup.bucket_for(model).unwrap_or("unassigned")
}

pub fn record_slot<'a>(model: &str, lookup: &'a ModelMetaLookup) -> &'a str {
    lookup.slot_for(model).unwrap_or("unassigned")
}

pub fn canonical_usage_source(r: &UsageEvent) -> String {
    let raw_src = r
        .provenance
        .harness
        .as_deref()
        .unwrap_or(&r.provenance.source_id)
        .trim()
        .to_ascii_lowercase()
        .replace('-', "_");
    match raw_src.as_str() {
        "gemini_cli" | "gemini" => "gemini_cli".into(),
        "claude_code" | "claude" => "claude_code".into(),
        "codex" | "codex_cli" => "codex".into(),
        "usage_store" | "discover_models" | "provider_sync" => "usage_store".into(),
        "live"
        | "backfill_trace"
        | "backfill_telemetry"
        | "backfill_traj"
        | "impromptu"
        | "impromptu_trajectories"
        | "impromptu_telemetry"
        | "impromptu_store" => "impromptu".into(),
        "" | "unknown" => "unknown".into(),
        _ => raw_src,
    }
}

pub fn record_endpoint(r: &UsageEvent) -> &str {
    let ep = r.target.endpoint.trim();
    if ep.is_empty() {
        "unknown"
    } else {
        ep
    }
}

pub fn record_token_job(r: &UsageEvent) -> &'static str {
    r.effective_token_job().as_str()
}

pub fn record_group_key(
    r: &UsageEvent,
    model: &str,
    lookup: &ModelMetaLookup,
    group_by: UsageGroupBy,
) -> String {
    match group_by {
        UsageGroupBy::Agent => {
            let ag = r.provenance.agent_id.trim();
            if ag.is_empty() {
                "unknown".into()
            } else {
                ag.to_string()
            }
        }
        UsageGroupBy::Source => canonical_usage_source(r),
        UsageGroupBy::Model => model.to_string(),
        UsageGroupBy::Bucket => record_bucket(r, model, lookup).to_string(),
        UsageGroupBy::Slot => record_slot(model, lookup).to_string(),
        UsageGroupBy::Endpoint => record_endpoint(r).to_string(),
        UsageGroupBy::TokenType => "token_type".into(),
        UsageGroupBy::TokenJob => record_token_job(r).to_string(),
        UsageGroupBy::Provider => {
            let p = r.target.provider.trim();
            if p.is_empty() { "unknown".into() } else { p.to_string() }
        }
        UsageGroupBy::Role => r
            .provenance
            .role
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("unassigned")
            .to_string(),
        UsageGroupBy::Host => {
            let h = r.provenance.host.trim();
            if h.is_empty() { "unknown".into() } else { h.to_string() }
        }
        UsageGroupBy::ContextTier => r.target.context_tier.as_str().to_string(),
        UsageGroupBy::ServiceTier => r
            .target
            .service_tier
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("standard")
            .to_string(),
        UsageGroupBy::RollupGroup => r
            .target
            .rollup_group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("unassigned")
            .to_string(),
    }
}

pub fn resolved_rollup_model<'a>(
    row: &'a UsageRollupRow,
    agent_models: &'a HashMap<String, String>,
) -> &'a str {
    let m = row.model.trim();
    if !m.is_empty() && m != "unknown" {
        return m;
    }
    agent_models
        .get(row.agent_id.trim())
        .map(String::as_str)
        .unwrap_or("unknown")
}

pub fn row_bucket<'a>(
    row: &'a UsageRollupRow,
    model: &str,
    lookup: &'a ModelMetaLookup,
) -> &'a str {
    let b = row.bucket_key.trim();
    if !b.is_empty() {
        return b;
    }
    lookup.bucket_for(model).unwrap_or("unassigned")
}

pub fn row_endpoint(row: &UsageRollupRow) -> &str {
    let ep = row.endpoint.trim();
    if ep.is_empty() { "unknown" } else { ep }
}

pub fn row_token_job(row: &UsageRollupRow) -> &str {
    if let Some(j) = row.token_job.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return j;
    }
    impromptu_turn::TokenJob::infer_from_role_or_agent(
        row.role.as_deref(),
        Some(row.agent_id.as_str()),
    )
    .as_str()
}

pub fn row_group_key(
    row: &UsageRollupRow,
    model: &str,
    lookup: &ModelMetaLookup,
    group_by: UsageGroupBy,
) -> String {
    match group_by {
        UsageGroupBy::Agent => {
            let ag = row.agent_id.trim();
            if ag.is_empty() { "unknown".into() } else { ag.to_string() }
        }
        UsageGroupBy::Source => row.source_id.clone(),
        UsageGroupBy::Model => model.to_string(),
        UsageGroupBy::Bucket => row_bucket(row, model, lookup).to_string(),
        UsageGroupBy::Slot => record_slot(model, lookup).to_string(),
        UsageGroupBy::Endpoint => row_endpoint(row).to_string(),
        UsageGroupBy::TokenType => "token_type".into(),
        UsageGroupBy::TokenJob => row_token_job(row).to_string(),
        UsageGroupBy::Provider => {
            let p = row.provider.trim();
            if p.is_empty() { "unknown".into() } else { p.to_string() }
        }
        UsageGroupBy::Role => row
            .role
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("unassigned")
            .to_string(),
        UsageGroupBy::Host => {
            let h = row.host.trim();
            if h.is_empty() { "unknown".into() } else { h.to_string() }
        }
        UsageGroupBy::ContextTier => row.context_tier.clone(),
        UsageGroupBy::ServiceTier => row
            .service_tier
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("standard")
            .to_string(),
        UsageGroupBy::RollupGroup => row
            .rollup_group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("unassigned")
            .to_string(),
    }
}

pub fn eq_or_bucket_match(candidate: &str, filter: &str) -> bool {
    wildcard_or_eq(candidate, filter)
        || candidate.rsplit_once(':').is_some_and(|(_, bare)| wildcard_or_eq(bare, filter))
}

pub fn wildcard_or_eq(candidate: &str, pattern: &str) -> bool {
    let c = candidate.trim().to_ascii_lowercase();
    let p = pattern.trim().to_ascii_lowercase();
    if p.contains('*') {
        let parts: Vec<&str> = p.split('*').collect();
        let mut idx = 0usize;
        for (i, part) in parts.iter().enumerate() {
            if part.is_empty() {
                continue;
            }
            if i == 0 && !p.starts_with('*') {
                if !c.starts_with(part) {
                    return false;
                }
                idx = part.len();
            } else if i == parts.len() - 1 && !p.ends_with('*') {
                return c[idx..].ends_with(part);
            } else if let Some(found) = c[idx..].find(part) {
                idx += found + part.len();
            } else {
                return false;
            }
        }
        true
    } else {
        c == p
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum QOp {
    Colon,
    Eq,
    NotEq,
    RegexLike,
    NotRegexLike,
}

pub enum QAst {
    And(Vec<QAst>),
    Or(Vec<QAst>),
    Not(Box<QAst>),
    Term(String),
    Facet { key: String, op: QOp, value: String },
}

#[derive(Clone, PartialEq, Eq)]
enum QTok {
    LParen,
    RParen,
    And,
    Or,
    Not,
    Word { text: String, quoted: bool, negated: bool },
}

fn tokenize_q(raw: &str) -> Vec<QTok> {
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        match bytes[i] {
            b'(' => {
                out.push(QTok::LParen);
                i += 1;
            }
            b')' => {
                out.push(QTok::RParen);
                i += 1;
            }
            _ => {
                let mut negated = false;
                if bytes[i] == b'-' && i + 1 < bytes.len() && !bytes[i + 1].is_ascii_whitespace() {
                    negated = true;
                    i += 1;
                }
                let mut val = String::new();
                let mut quoted = false;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && bytes[i] != b'('
                    && bytes[i] != b')'
                {
                    if bytes[i] == b'"' || bytes[i] == b'\'' {
                        let quote = bytes[i];
                        quoted = true;
                        i += 1;
                        while i < bytes.len() && bytes[i] != quote {
                            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                                i += 1;
                            }
                            val.push(bytes[i] as char);
                            i += 1;
                        }
                        if i < bytes.len() && bytes[i] == quote {
                            i += 1;
                        }
                    } else {
                        val.push(bytes[i] as char);
                        i += 1;
                    }
                }
                if val.is_empty() {
                    continue;
                }
                if !quoted && !negated {
                    match val.to_ascii_uppercase().as_str() {
                        "AND" => {
                            out.push(QTok::And);
                            continue;
                        }
                        "OR" => {
                            out.push(QTok::Or);
                            continue;
                        }
                        "NOT" => {
                            out.push(QTok::Not);
                            continue;
                        }
                        _ => {}
                    }
                }
                out.push(QTok::Word { text: val, quoted, negated });
            }
        }
    }
    out
}

fn parse_q_word(text: &str) -> QAst {
    let ops: [(&str, QOp); 5] = [
        ("!~", QOp::NotRegexLike),
        ("=~", QOp::RegexLike),
        ("!=", QOp::NotEq),
        ("=", QOp::Eq),
        (":", QOp::Colon),
    ];
    let mut best: Option<(usize, &str, QOp)> = None;
    for &(sym, op) in &ops {
        if let Some(pos) = text.find(sym) {
            if pos > 0 && best.is_none_or(|(bp, _, _)| pos < bp) {
                best = Some((pos, sym, op));
            }
        }
    }
    if let Some((pos, sym, op)) = best {
        let key = text[..pos].trim().to_ascii_lowercase();
        let val = text[pos + sym.len()..].trim().trim_matches('"').trim_matches('\'').to_string();
        if !key.is_empty() && !val.is_empty() {
            return QAst::Facet { key, op, value: val };
        }
    }
    QAst::Term(text.to_string())
}

const MAX_Q_PARSE_DEPTH: usize = 32;

fn parse_q_or(toks: &[QTok], pos: &mut usize, depth: usize) -> Option<QAst> {
    if depth > MAX_Q_PARSE_DEPTH {
        return None;
    }
    let mut parts = vec![parse_q_and(toks, pos, depth)?];
    while matches!(toks.get(*pos), Some(QTok::Or)) {
        *pos += 1;
        if let Some(rhs) = parse_q_and(toks, pos, depth) {
            parts.push(rhs);
        }
    }
    Some(if parts.len() == 1 { parts.remove(0) } else { QAst::Or(parts) })
}

fn parse_q_and(toks: &[QTok], pos: &mut usize, depth: usize) -> Option<QAst> {
    if depth > MAX_Q_PARSE_DEPTH {
        return None;
    }
    let mut parts = vec![parse_q_unary(toks, pos, depth)?];
    loop {
        if matches!(toks.get(*pos), Some(QTok::And)) {
            *pos += 1;
            if let Some(rhs) = parse_q_unary(toks, pos, depth) {
                parts.push(rhs);
                continue;
            }
            break;
        }
        if matches!(toks.get(*pos), Some(QTok::LParen | QTok::Not | QTok::Word { .. })) {
            if let Some(rhs) = parse_q_unary(toks, pos, depth) {
                parts.push(rhs);
                continue;
            }
        }
        break;
    }
    Some(if parts.len() == 1 { parts.remove(0) } else { QAst::And(parts) })
}

fn parse_q_unary(toks: &[QTok], pos: &mut usize, depth: usize) -> Option<QAst> {
    if depth > MAX_Q_PARSE_DEPTH {
        return None;
    }
    match toks.get(*pos) {
        Some(QTok::Not) => {
            *pos += 1;
            parse_q_unary(toks, pos, depth + 1).map(|c| QAst::Not(Box::new(c)))
        }
        Some(QTok::LParen) => {
            *pos += 1;
            let inner = parse_q_or(toks, pos, depth + 1);
            if matches!(toks.get(*pos), Some(QTok::RParen)) {
                *pos += 1;
            }
            inner
        }
        Some(QTok::Word { text, quoted, negated }) => {
            *pos += 1;
            let node = if *quoted && !text.contains(':') && !text.contains('=') {
                QAst::Term(text.clone())
            } else {
                parse_q_word(text)
            };
            Some(if *negated { QAst::Not(Box::new(node)) } else { node })
        }
        _ => None,
    }
}

pub fn parse_q_ast(raw: &str) -> Option<QAst> {
    let toks = tokenize_q(raw);
    if toks.is_empty() {
        return None;
    }
    let mut pos = 0usize;
    parse_q_or(&toks, &mut pos, 0)
}

fn match_facet_val(candidate: &str, want: &str, op: QOp, is_model: bool, is_bucket: bool) -> bool {
    match op {
        QOp::RegexLike | QOp::NotRegexLike => {
            let pat = want.trim().trim_matches('*').to_ascii_lowercase();
            pat.is_empty() || candidate.to_ascii_lowercase().contains(&pat)
        }
        QOp::Colon | QOp::Eq | QOp::NotEq => {
            if is_model {
                wildcard_or_eq(candidate, want)
                    || (!want.contains(':')
                        && candidate
                            .split_once(':')
                            .is_some_and(|(_, bare)| wildcard_or_eq(bare, want)))
            } else if is_bucket {
                eq_or_bucket_match(candidate, want)
            } else {
                wildcard_or_eq(candidate, want)
            }
        }
    }
}

struct FacetView<'a> {
    ag: &'a str,
    src: &'a str,
    model: &'a str,
    ep: &'a str,
    bk: &'a str,
    slot: &'a str,
    prov: &'a str,
    job: &'a str,
    role: &'a str,
    host: &'a str,
    context_tier: &'a str,
    service_tier: &'a str,
    rollup_group: &'a str,
    task_id: &'a str,
    session_id: &'a str,
}

fn eval_q_ast_view(ast: &QAst, v: &FacetView<'_>, lookup: &ModelMetaLookup) -> bool {
    match ast {
        QAst::And(xs) => xs.iter().all(|c| eval_q_ast_view(c, v, lookup)),
        QAst::Or(xs) => xs.iter().any(|c| eval_q_ast_view(c, v, lookup)),
        QAst::Not(c) => !eval_q_ast_view(c, v, lookup),
        QAst::Term(tok) => {
            let vals: Vec<&str> = tok.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
            vals.iter().any(|w| {
                let fields = [
                    v.ag,
                    v.src,
                    v.model,
                    v.ep,
                    v.bk,
                    v.slot,
                    v.prov,
                    v.job,
                    v.role,
                    v.host,
                    v.rollup_group,
                ];
                if w.contains('*') {
                    fields.iter().any(|f| wildcard_or_eq(f, w))
                } else {
                    let lc = w.to_ascii_lowercase();
                    fields.iter().any(|f| f.to_ascii_lowercase().contains(&lc))
                }
            })
        }
        QAst::Facet { key, op, value } => {
            let vals: Vec<&str> =
                value.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
            if vals.is_empty() {
                return true;
            }
            let pos = match key.as_str() {
                "agent" => vals.iter().any(|w| match_facet_val(v.ag, w, *op, false, false)),
                "source" | "src" => {
                    vals.iter().any(|w| match_facet_val(v.src, w, *op, false, false))
                }
                "model" => vals.iter().any(|w| match_facet_val(v.model, w, *op, true, false)),
                "endpoint" | "surface" => {
                    vals.iter().any(|w| match_facet_val(v.ep, w, *op, false, false))
                }
                "bucket" | "pool" => vals.iter().any(|w| match_facet_val(v.bk, w, *op, false, true)),
                "slot" => vals.iter().any(|w| match_facet_val(v.slot, w, *op, false, false)),
                "provider" => vals.iter().any(|w| match_facet_val(v.prov, w, *op, false, false)),
                "token_job" | "job" => {
                    vals.iter().any(|w| match_facet_val(v.job, w, *op, false, false))
                }
                "role" => vals.iter().any(|w| match_facet_val(v.role, w, *op, false, false)),
                "host" => vals.iter().any(|w| match_facet_val(v.host, w, *op, false, false)),
                "context_tier" => {
                    vals.iter().any(|w| match_facet_val(v.context_tier, w, *op, false, false))
                }
                "service_tier" => {
                    vals.iter().any(|w| match_facet_val(v.service_tier, w, *op, false, false))
                }
                "rollup_group" => {
                    vals.iter().any(|w| match_facet_val(v.rollup_group, w, *op, false, false))
                }
                "task_id" => vals.iter().any(|w| match_facet_val(v.task_id, w, *op, false, false)),
                "session_id" => {
                    vals.iter().any(|w| match_facet_val(v.session_id, w, *op, false, false))
                }
                "constraint" => {
                    let kinds = lookup.constraints_for(v.model, v.bk);
                    if kinds.is_empty() {
                        vals.iter().any(|w| match_facet_val("unmetered", w, *op, false, false))
                    } else {
                        vals.iter().any(|w| {
                            kinds.iter().any(|k| match_facet_val(k, w, *op, false, false))
                        })
                    }
                }
                _ => {
                    let lc = value.to_ascii_lowercase();
                    [
                        v.ag,
                        v.src,
                        v.model,
                        v.ep,
                        v.bk,
                        v.slot,
                        v.prov,
                        v.job,
                        v.role,
                        v.host,
                        v.rollup_group,
                    ]
                    .iter()
                    .any(|f| f.to_ascii_lowercase().contains(&lc))
                }
            };
            match op {
                QOp::NotEq | QOp::NotRegexLike => !pos,
                _ => pos,
            }
        }
    }
}

pub fn query_mentions_event_only_field(ast: &QAst) -> bool {
    match ast {
        QAst::And(xs) | QAst::Or(xs) => xs.iter().any(query_mentions_event_only_field),
        QAst::Not(c) => query_mentions_event_only_field(c),
        QAst::Term(_) => false,
        QAst::Facet { key, .. } => matches!(key.as_str(), "task_id" | "session_id"),
    }
}

pub fn eval_q_ast(ast: &QAst, r: &UsageEvent, model: &str, lookup: &ModelMetaLookup) -> bool {
    let ag = if r.provenance.agent_id.trim().is_empty() {
        "unknown"
    } else {
        r.provenance.agent_id.trim()
    };
    let src = canonical_usage_source(r);
    let ep = record_endpoint(r);
    let bk = record_bucket(r, model, lookup);
    let slot = record_slot(model, lookup);
    let view = FacetView {
        ag,
        src: &src,
        model,
        ep,
        bk,
        slot,
        prov: r.target.provider.as_str(),
        job: record_token_job(r),
        role: r.provenance.role.as_deref().unwrap_or(""),
        host: r.provenance.host.as_str(),
        context_tier: r.target.context_tier.as_str(),
        service_tier: r.target.service_tier.as_deref().unwrap_or(""),
        rollup_group: r.target.rollup_group.as_deref().unwrap_or(""),
        task_id: r.provenance.task_id.as_deref().unwrap_or(""),
        session_id: r.provenance.session_id.as_deref().unwrap_or(""),
    };
    eval_q_ast_view(ast, &view, lookup)
}

pub fn eval_q_ast_rollup(
    ast: &QAst,
    row: &UsageRollupRow,
    model: &str,
    lookup: &ModelMetaLookup,
) -> bool {
    let ag = if row.agent_id.trim().is_empty() {
        "unknown"
    } else {
        row.agent_id.trim()
    };
    let ep = row_endpoint(row);
    let bk = row_bucket(row, model, lookup);
    let slot = record_slot(model, lookup);
    let view = FacetView {
        ag,
        src: row.source_id.as_str(),
        model,
        ep,
        bk,
        slot,
        prov: row.provider.as_str(),
        job: row_token_job(row),
        role: row.role.as_deref().unwrap_or(""),
        host: row.host.as_str(),
        context_tier: row.context_tier.as_str(),
        service_tier: row.service_tier.as_deref().unwrap_or(""),
        rollup_group: row.rollup_group.as_deref().unwrap_or(""),
        task_id: "",
        session_id: "",
    };
    eval_q_ast_view(ast, &view, lookup)
}

pub fn collect_guardrail_sets(
    models: &[Value],
    quota_profiles: &[Value],
) -> (HashSet<String>, HashSet<String>) {
    let bucket_keys: HashSet<String> = quota_profiles
        .iter()
        .filter_map(|p| p.get("bucket_key").and_then(Value::as_str).map(|s| s.to_string()))
        .collect();
    let mut guardrail_buckets = HashSet::new();
    let mut guardrail_slots = HashSet::new();
    for m in models {
        let bk = model_bucket_key(m);
        let slot = m
            .get("slot_family")
            .and_then(Value::as_str)
            .or_else(|| {
                m.get("meta").and_then(|meta| meta.get("slot_family")).and_then(Value::as_str)
            })
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let has_gb = has_guardrail_signals(m.get("guardrail_bounds"))
            || has_guardrail_signals(m.get("meta").and_then(|meta| meta.get("guardrail_bounds")));
        if let Some(bk_str) = bk {
            if !bucket_keys.contains(&bk_str) && has_gb {
                guardrail_buckets.insert(bk_str);
            }
        } else if has_gb {
            if let Some(s) = slot {
                guardrail_slots.insert(s.to_string());
            }
        }
    }
    (guardrail_buckets, guardrail_slots)
}
