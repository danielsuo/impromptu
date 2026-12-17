//! Query AST parsing, facet matching, and model/slot/regime metadata index for usage views.

use crate::usage_store::UsageRecord;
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
            other => Err(format!(
                "invalid group_by '{other}'; expected agent, source, model, bucket, slot, endpoint, or token_type"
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
        }
    }
}

#[derive(Default)]
pub struct ModelMetaLookup {
    pub slots: HashMap<String, String>,
    pub buckets: HashMap<String, String>,
    pub model_regimes: HashMap<String, String>,
    pub bucket_regimes: HashMap<String, String>,
}

pub fn has_guardrail_signals(v: Option<&Value>) -> bool {
    let Some(gb) = v.and_then(Value::as_object) else {
        return false;
    };
    gb.get("bounds").is_some_and(|x| !x.is_null())
        || gb.get("series_24h").and_then(Value::as_array).is_some_and(|a| !a.is_empty())
        || gb.get("slot_id").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
}

pub fn classify_regime(model: Option<&Value>, bucket: Option<&Value>) -> &'static str {
    let m_meta = model.and_then(|v| v.get("meta"));
    let gb = model
        .and_then(|v| v.get("guardrail_bounds").or_else(|| m_meta.and_then(|mm| mm.get("guardrail_bounds"))))
        .or_else(|| bucket.and_then(|b| b.get("guardrail_bounds")));
    if has_guardrail_signals(gb) {
        return "shared_guardrail";
    }
    let cap = bucket
        .and_then(|b| b.get("capacity"))
        .and_then(Value::as_f64)
        .filter(|c| c.is_finite() && *c > 0.0);
    let win_str = bucket.and_then(|b| b.get("window")).and_then(Value::as_str).unwrap_or("");
    let cap_unit = bucket.and_then(|b| b.get("capacity_unit")).and_then(Value::as_str).unwrap_or("");
    let win_lc = win_str.to_ascii_lowercase();
    let unit_lc = cap_unit.to_ascii_lowercase();
    let is_per_sec_or_min = ["1m", "rpm", "qps", "tps", "tpm", "sec"].iter().any(|k| win_lc == *k || win_lc.contains(k))
        || ["/min", "/s", "/sec", "rpm", "qps", "tps", "tpm"].iter().any(|k| unit_lc.contains(k));
    let b_no_limit = bucket.and_then(|b| b.get("no_limit")).and_then(Value::as_bool).unwrap_or(false);
    let m_no_limit = model
        .and_then(|m| m.get("no_limit").or_else(|| m_meta.and_then(|mm| mm.get("no_limit"))))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let has_windowed = !b_no_limit
        && (bucket.is_some_and(|b| {
            b.get("remaining_fraction").is_some_and(|x| !x.is_null())
                || b.get("remaining_pct").is_some_and(|x| !x.is_null())
                || b.get("reset_time_ms").is_some_and(|x| !x.is_null())
                || b.get("burn_pct_per_hr").is_some_and(|x| !x.is_null())
                || b.get("eta_exhaust_ms").is_some_and(|x| !x.is_null())
        }) || model.is_some_and(|m| m.get("quota_pct").or_else(|| m_meta.and_then(|mm| mm.get("quota_pct"))).is_some_and(|x| !x.is_null()))
            || (cap.is_some() && !win_lc.is_empty() && !is_per_sec_or_min));
    let agg_429 = model
        .and_then(|m| m.get("aggregate_capacity_429_pct").or_else(|| m_meta.and_then(|mm| mm.get("aggregate_capacity_429_pct"))))
        .and_then(Value::as_f64);
    if is_per_sec_or_min && (cap.is_some() || agg_429.is_some()) {
        return "rate_ceiling";
    }
    if has_windowed && !is_per_sec_or_min {
        return "windowed_pool";
    }
    if !b_no_limit && !m_no_limit && cap.is_some() {
        return "rate_ceiling";
    }
    if !b_no_limit && !m_no_limit && agg_429.is_some_and(|v| v > 0.0) {
        return "rate_ceiling";
    }
    "unmetered"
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
    pub fn from_models_and_buckets(models: &[Value], quota_buckets: &[Value]) -> Self {
        let mut out = Self::default();
        let mut bucket_map: HashMap<String, &Value> = HashMap::new();
        for b in quota_buckets {
            if let Some(bk) = b.get("bucket_key").or_else(|| b.get("bucketKey")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                bucket_map.insert(bk.to_string(), b);
                out.bucket_regimes.insert(bk.to_string(), classify_regime(None, Some(b)).to_string());
            }
        }
        let mut guardrail_slots: HashSet<String> = HashSet::new();
        for m in models {
            let slot = m
                .get("slot_family")
                .and_then(Value::as_str)
                .or_else(|| m.get("meta").and_then(|meta| meta.get("slot_family")).and_then(Value::as_str))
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
                .or_else(|| m.get("meta").and_then(|meta| meta.get("slot_family")).and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let bucket = model_bucket_key(m);
            let bucket_val = bucket.as_deref().and_then(|bk| bucket_map.get(bk).copied());
            let regime = if slot.as_ref().is_some_and(|s| guardrail_slots.contains(s)) {
                "shared_guardrail".to_string()
            } else {
                classify_regime(Some(m), bucket_val).to_string()
            };
            let mut keys: Vec<String> = Vec::new();
            for k in ["id", "slug", "display_name"] {
                if let Some(v) = m.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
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
                for a in arr.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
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
                out.model_regimes.entry(k).or_insert_with(|| regime.clone());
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

    pub fn regime_for(&self, model: &str, bucket: &str) -> &str {
        self.model_regimes
            .get(model)
            .or_else(|| model.split_once(':').and_then(|(_, bare)| self.model_regimes.get(bare)))
            .or_else(|| self.bucket_regimes.get(bucket))
            .map(String::as_str)
            .unwrap_or("unmetered")
    }
}

pub fn split_csv_terms(raw: Option<&str>) -> Vec<String> {
    raw.map(|s| {
        s.split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .collect()
    })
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

pub fn record_bucket<'a>(r: &'a UsageRecord, model: &str, lookup: &'a ModelMetaLookup) -> &'a str {
    let b = r.bucket_key.trim();
    if !b.is_empty() {
        return b;
    }
    lookup.bucket_for(model).unwrap_or("unassigned")
}

pub fn record_slot<'a>(model: &str, lookup: &'a ModelMetaLookup) -> &'a str {
    lookup.slot_for(model).unwrap_or("unassigned")
}

pub fn canonical_usage_source(r: &UsageRecord) -> String {
    let raw = r.source.trim().to_ascii_lowercase().replace('-', "_");
    match raw.as_str() {
        "gemini_cli" => "gemini_cli".into(),
        "claude_code" => "claude_code".into(),
        "codex" | "codex_cli" => "codex".into(),
        "usage_store" | "discover_models" => "usage_store".into(),
        "live"
        | "backfill_trace"
        | "impromptu"
        | "impromptu_trajectories"
        | "impromptu_telemetry"
        | "impromptu_store" => "impromptu".into(),
        "collector_1m" => {
            let ag = r.agent_id.trim().to_ascii_lowercase().replace('-', "_");
            if ag == "gemini_cli" {
                "gemini_cli".into()
            } else if ag == "claude_code" {
                "claude_code".into()
            } else if ag == "codex_cli" || ag == "codex" {
                "codex".into()
            } else {
                "collector_1m".into()
            }
        }
        "" | "unknown" => "unknown".into(),
        _ => raw,
    }
}

pub fn record_endpoint(r: &UsageRecord) -> &str {
    let ep = r.endpoint.trim();
    if ep.is_empty() { "unknown" } else { ep }
}

pub fn record_group_key(
    r: &UsageRecord,
    model: &str,
    lookup: &ModelMetaLookup,
    group_by: UsageGroupBy,
) -> String {
    match group_by {
        UsageGroupBy::Agent => {
            if r.agent_id.is_empty() { "unknown".into() } else { r.agent_id.clone() }
        }
        UsageGroupBy::Source => canonical_usage_source(r),
        UsageGroupBy::Model => model.to_string(),
        UsageGroupBy::Bucket => record_bucket(r, model, lookup).to_string(),
        UsageGroupBy::Slot => record_slot(model, lookup).to_string(),
        UsageGroupBy::Endpoint => record_endpoint(r).to_string(),
        UsageGroupBy::TokenType => "token_type".into(),
    }
}

pub fn eq_or_bucket_match(candidate: &str, filter: &str) -> bool {
    wildcard_or_eq(candidate, filter)
        || candidate
            .rsplit_once(':')
            .is_some_and(|(_, bare)| wildcard_or_eq(bare, filter))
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
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'(' && bytes[i] != b')' {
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

pub fn eval_q_ast(ast: &QAst, r: &UsageRecord, model: &str, lookup: &ModelMetaLookup) -> bool {
    let ag = if r.agent_id.is_empty() { "unknown" } else { r.agent_id.as_str() };
    let src = canonical_usage_source(r);
    let ep = record_endpoint(r);
    let bk = record_bucket(r, model, lookup);
    let slot = record_slot(model, lookup);
    match ast {
        QAst::And(xs) => xs.iter().all(|c| eval_q_ast(c, r, model, lookup)),
        QAst::Or(xs) => xs.iter().any(|c| eval_q_ast(c, r, model, lookup)),
        QAst::Not(c) => !eval_q_ast(c, r, model, lookup),
        QAst::Term(tok) => {
            let vals: Vec<&str> = tok.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
            vals.iter().any(|w| {
                let fields = [ag, src.as_str(), model, ep, bk, slot, r.provider.as_str()];
                if w.contains('*') {
                    fields.iter().any(|f| wildcard_or_eq(f, w))
                } else {
                    let lc = w.to_ascii_lowercase();
                    fields.iter().any(|f| f.to_ascii_lowercase().contains(&lc))
                }
            })
        }
        QAst::Facet { key, op, value } => {
            let vals: Vec<&str> = value.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
            if vals.is_empty() {
                return true;
            }
            let pos = match key.as_str() {
                "agent" => vals.iter().any(|w| match_facet_val(ag, w, *op, false, false)),
                "source" | "src" => vals
                    .iter()
                    .any(|w| match_facet_val(&src, w, *op, false, false)),
                "model" => vals.iter().any(|w| match_facet_val(model, w, *op, true, false)),
                "endpoint" | "surface" => vals.iter().any(|w| match_facet_val(ep, w, *op, false, false)),
                "bucket" | "pool" => vals.iter().any(|w| match_facet_val(bk, w, *op, false, true)),
                "slot" => vals.iter().any(|w| match_facet_val(slot, w, *op, false, false)),
                "provider" => vals.iter().any(|w| match_facet_val(&r.provider, w, *op, false, false)),
                "regime" => {
                    let reg = lookup.regime_for(model, bk);
                    vals.iter().any(|w| match_facet_val(reg, w, *op, false, false))
                }
                _ => {
                    let lc = value.to_ascii_lowercase();
                    [ag, src.as_str(), model, ep, bk, slot, r.provider.as_str()]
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

pub fn collect_guardrail_sets(
    models: &[Value],
    quota_buckets: &[Value],
) -> (HashSet<String>, HashSet<String>) {
    let bucket_keys: HashSet<String> = quota_buckets
        .iter()
        .filter_map(|b| b.get("bucket_key").and_then(Value::as_str).map(|s| s.to_string()))
        .collect();
    let mut guardrail_buckets = HashSet::new();
    let mut guardrail_slots = HashSet::new();
    for m in models {
        let bk = model_bucket_key(m);
        let slot = m
            .get("slot_family")
            .and_then(Value::as_str)
            .or_else(|| m.get("meta").and_then(|meta| meta.get("slot_family")).and_then(Value::as_str))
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
