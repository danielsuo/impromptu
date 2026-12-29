//! Paired statistical scoring, `PriceSchedule` cost attribution, and Pareto frontier math
//! (`0` new external crates).
//!
//! Bootstrap confidence intervals use **single-stage paired task-cluster resampling** over
//! per-task estimates (including exact unbiased `pass@k` and `pass^k`), avoiding the
//! duplicate-draw bias of resampling trials with replacement inside small per-task `n_i`.

use crate::types::sha256_hex;
use crate::EvalRecord;
use impromptu_core::agent::models_wire::usage::CostSource;
use impromptu_core::agent::wire::UsageCostSource;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub const DEFAULT_BOOTSTRAP_RESAMPLES: usize = 10_000;
pub const DEFAULT_ALPHA: f64 = 0.05;
pub const DEFAULT_STATS_SEED: u64 = 20_261_229;
pub const PRICE_SCHEDULE_SCHEMA_VERSION: u32 = 1;
const PARETO_EPS: f64 = 1e-12;

/// Deterministic seeded `SplitMix64` PRNG for reproducible bootstrap resampling and scheduling.
#[derive(Debug, Clone, Copy)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Returns a uniformly distributed integer in `0..upper` via Lemire's unbiased rejection
    /// method. Panics only if `upper == 0`.
    pub fn gen_range_usize(&mut self, upper: usize) -> usize {
        assert!(upper > 0, "gen_range_usize requires upper > 0");
        let bound = upper as u64;
        let mut m = u128::from(self.next_u64()) * u128::from(bound);
        let mut low = m as u64;
        if low < bound {
            let threshold = bound.wrapping_neg() % bound;
            while low < threshold {
                m = u128::from(self.next_u64()) * u128::from(bound);
                low = m as u64;
            }
        }
        (m >> 64) as usize
    }

    /// Deterministic Fisher-Yates in-place shuffle.
    pub fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = self.gen_range_usize(i + 1);
            slice.swap(i, j);
        }
    }
}

/// Unbiased `pass@k = 1 - C(n - c, k) / C(n, k)` computed in numerically stable product form.
///
/// Returns `None` when `k == 0`, `n == 0`, `k > n`, or `c > n`.
pub fn unbiased_pass_at_k(n: usize, c: usize, k: usize) -> Option<f64> {
    if k == 0 || n == 0 || k > n || c > n {
        return None;
    }
    if n - c < k {
        return Some(1.0);
    }
    if c == 0 {
        return Some(0.0);
    }
    let kf = k as f64;
    let mut prod = 1.0f64;
    for i in (n - c + 1)..=n {
        prod *= 1.0 - kf / (i as f64);
    }
    Some((1.0 - prod).clamp(0.0, 1.0))
}

/// Unbiased `pass^k = C(c, k) / C(n, k)` (all-`k` reliability) in numerically stable product form.
///
/// Returns `None` when `k == 0`, `n == 0`, `k > n`, or `c > n`.
pub fn unbiased_pass_pow_k(n: usize, c: usize, k: usize) -> Option<f64> {
    if k == 0 || n == 0 || k > n || c > n {
        return None;
    }
    if c < k {
        return Some(0.0);
    }
    if c == n {
        return Some(1.0);
    }
    let mut prod = 1.0f64;
    for j in 0..k {
        prod *= ((c - j) as f64) / ((n - j) as f64);
    }
    Some(prod.clamp(0.0, 1.0))
}

/// Per-task flake index `4 * p * (1 - p)` in `[0, 1]`, defined for `n >= 3` valid trials.
pub fn task_flake_index(n: usize, c: usize) -> Option<f64> {
    if n < 3 || c > n {
        return None;
    }
    let p = (c as f64) / (n as f64);
    Some((4.0 * p * (1.0 - p)).clamp(0.0, 1.0))
}

/// Paired percentile bootstrap confidence interval for `candidate - baseline`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BootstrapCi {
    pub baseline: f64,
    pub candidate: f64,
    pub delta: f64,
    pub ci_low: f64,
    pub ci_high: f64,
    pub alpha: f64,
    pub resamples: usize,
    pub n_tasks: usize,
}

/// Single-stage paired task-cluster bootstrap CI for the difference of task means
/// `mean(candidate) - mean(baseline)`.
///
/// Each element of `pairs` is `(baseline_task_estimate, candidate_task_estimate)` for one shared
/// task. For `pass@k` / `pass^k`, callers pass each task's unbiased estimator directly so tasks
/// are resampled as intact clusters without inner-trial duplicate-draw bias.
pub fn paired_cluster_bootstrap_mean(
    pairs: &[(f64, f64)],
    resamples: usize,
    alpha: f64,
    seed: u64,
) -> Result<Option<BootstrapCi>, String> {
    validate_bootstrap_params(pairs, alpha)?;
    if pairs.is_empty() {
        return Ok(None);
    }
    let n = pairs.len();
    let inv_n = 1.0 / (n as f64);
    let baseline = pairs.iter().map(|(b, _)| *b).sum::<f64>() * inv_n;
    let candidate = pairs.iter().map(|(_, c)| *c).sum::<f64>() * inv_n;
    let delta = candidate - baseline;
    if resamples == 0 || n == 1 {
        return Ok(Some(BootstrapCi {
            baseline,
            candidate,
            delta,
            ci_low: delta,
            ci_high: delta,
            alpha,
            resamples,
            n_tasks: n,
        }));
    }
    let diffs: Vec<f64> = pairs.iter().map(|(b, c)| c - b).collect();
    if diffs.iter().all(|&d| d == diffs[0]) {
        return Ok(Some(BootstrapCi {
            baseline,
            candidate,
            delta,
            ci_low: delta,
            ci_high: delta,
            alpha,
            resamples,
            n_tasks: n,
        }));
    }
    let mut rng = SplitMix64::new(seed);
    let mut draws = Vec::with_capacity(resamples);
    for _ in 0..resamples {
        let mut sum = 0.0f64;
        for _ in 0..n {
            sum += diffs[rng.gen_range_usize(n)];
        }
        draws.push(sum * inv_n);
    }
    draws.sort_by(f64::total_cmp);
    let ci_low = sorted_quantile(&draws, alpha * 0.5);
    let ci_high = sorted_quantile(&draws, 1.0 - alpha * 0.5);
    Ok(Some(BootstrapCi {
        baseline,
        candidate,
        delta,
        ci_low,
        ci_high,
        alpha,
        resamples,
        n_tasks: n,
    }))
}

/// Single-stage paired task-cluster bootstrap CI for `median(candidate) - median(baseline)`.
pub fn paired_cluster_bootstrap_median(
    pairs: &[(f64, f64)],
    resamples: usize,
    alpha: f64,
    seed: u64,
) -> Result<Option<BootstrapCi>, String> {
    validate_bootstrap_params(pairs, alpha)?;
    if pairs.is_empty() {
        return Ok(None);
    }
    let n = pairs.len();
    let mut b_buf: Vec<f64> = pairs.iter().map(|(b, _)| *b).collect();
    let mut c_buf: Vec<f64> = pairs.iter().map(|(_, c)| *c).collect();
    b_buf.sort_by(f64::total_cmp);
    c_buf.sort_by(f64::total_cmp);
    let baseline = sorted_quantile(&b_buf, 0.5);
    let candidate = sorted_quantile(&c_buf, 0.5);
    let delta = candidate - baseline;
    if resamples == 0 || n == 1 {
        return Ok(Some(BootstrapCi {
            baseline,
            candidate,
            delta,
            ci_low: delta,
            ci_high: delta,
            alpha,
            resamples,
            n_tasks: n,
        }));
    }
    let mut rng = SplitMix64::new(seed);
    let mut draws = Vec::with_capacity(resamples);
    for _ in 0..resamples {
        for slot in 0..n {
            let (b, c) = pairs[rng.gen_range_usize(n)];
            b_buf[slot] = b;
            c_buf[slot] = c;
        }
        b_buf.sort_by(f64::total_cmp);
        c_buf.sort_by(f64::total_cmp);
        draws.push(sorted_quantile(&c_buf, 0.5) - sorted_quantile(&b_buf, 0.5));
    }
    draws.sort_by(f64::total_cmp);
    Ok(Some(BootstrapCi {
        baseline,
        candidate,
        delta,
        ci_low: sorted_quantile(&draws, alpha * 0.5),
        ci_high: sorted_quantile(&draws, 1.0 - alpha * 0.5),
        alpha,
        resamples,
        n_tasks: n,
    }))
}

fn validate_bootstrap_params(pairs: &[(f64, f64)], alpha: f64) -> Result<(), String> {
    if !alpha.is_finite() || alpha <= 0.0 || alpha >= 1.0 {
        return Err(format!("bootstrap alpha must be finite in (0, 1), got {alpha}"));
    }
    for (i, (b, c)) in pairs.iter().enumerate() {
        if !b.is_finite() || !c.is_finite() {
            return Err(format!("bootstrap pair {i} contains non-finite value ({b}, {c})"));
        }
    }
    Ok(())
}

/// Linearly interpolated quantile on a non-empty sorted slice (`q` in `[0, 1]`).
pub fn sorted_quantile(sorted: &[f64], q: f64) -> f64 {
    debug_assert!(!sorted.is_empty());
    if sorted.len() == 1 {
        return sorted[0];
    }
    let pos = q.clamp(0.0, 1.0) * ((sorted.len() - 1) as f64);
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    if lo == hi {
        sorted[lo]
    } else {
        let frac = pos - (lo as f64);
        sorted[lo] + frac * (sorted[hi] - sorted[lo])
    }
}

/// Exact two-sided McNemar test result on paired binary outcomes.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct McNemarResult {
    /// Both baseline and candidate passed.
    pub n11: usize,
    /// Baseline passed, candidate failed (`b`).
    pub n10: usize,
    /// Baseline failed, candidate passed (`c`).
    pub n01: usize,
    /// Both baseline and candidate failed.
    pub n00: usize,
    /// Total discordant pairs (`b + c`).
    pub discordant: usize,
    /// Exact two-sided binomial tail p-value (`1.0` when `b + c == 0`).
    pub exact_p: f64,
    /// Two-sided mid-p value (`1.0` when `b + c == 0`).
    pub mid_p: f64,
    /// Optional Holm-Bonferroni adjusted p-value across multiple non-baseline arms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adjusted_p: Option<f64>,
}

/// Computes the exact two-sided McNemar p-value and mid-p on discordant counts `(b, c)` in
/// log-space so arbitrarily large counts neither overflow nor underflow.
pub fn exact_mcnemar_from_counts(n11: usize, n10: usize, n01: usize, n00: usize) -> McNemarResult {
    let d = n10.saturating_add(n01);
    if d == 0 {
        return McNemarResult {
            n11,
            n10,
            n01,
            n00,
            discordant: 0,
            exact_p: 1.0,
            mid_p: 1.0,
            adjusted_p: None,
        };
    }
    let m = n10.min(n01);
    let log_half_d = -(d as f64) * std::f64::consts::LN_2;
    let mut log_pmfs = Vec::with_capacity(m + 1);
    let mut log_c = 0.0f64;
    log_pmfs.push(log_half_d);
    for i in 1..=m {
        log_c += ((d - i + 1) as f64).ln() - (i as f64).ln();
        log_pmfs.push(log_c + log_half_d);
    }
    let max_log = log_pmfs[m];
    let sum_scaled: f64 = log_pmfs.iter().map(|&lp| (lp - max_log).exp()).sum();
    let tail = (max_log + sum_scaled.ln()).exp().clamp(0.0, 1.0);
    let pmf_m = max_log.exp().clamp(0.0, 1.0);
    let exact_p = if n10 == n01 { 1.0 } else { (2.0 * tail).clamp(0.0, 1.0) };
    let mid_p = if n10 == n01 {
        (1.0 - 0.5 * pmf_m).clamp(0.0, 1.0)
    } else {
        (2.0 * tail - pmf_m).clamp(0.0, 1.0)
    };
    McNemarResult { n11, n10, n01, n00, discordant: d, exact_p, mid_p, adjusted_p: None }
}

/// Computes the exact two-sided McNemar test from paired `(baseline_passed, candidate_passed)`.
pub fn exact_mcnemar(pairs: &[(bool, bool)]) -> McNemarResult {
    let (mut n11, mut n10, mut n01, mut n00) = (0, 0, 0, 0);
    for &(b, c) in pairs {
        match (b, c) {
            (true, true) => n11 += 1,
            (true, false) => n10 += 1,
            (false, true) => n01 += 1,
            (false, false) => n00 += 1,
        }
    }
    exact_mcnemar_from_counts(n11, n10, n01, n00)
}

/// Applies step-down Holm-Bonferroni multiple-testing adjustment, preserving input order.
pub fn holm_bonferroni(p_values: &[f64]) -> Vec<f64> {
    let m = p_values.len();
    if m == 0 {
        return Vec::new();
    }
    let mut order: Vec<usize> = (0..m).collect();
    order.sort_by(|&a, &b| p_values[a].total_cmp(&p_values[b]));
    let mut out = vec![1.0; m];
    let mut running_max = 0.0f64;
    for (rank, &idx) in order.iter().enumerate() {
        let adj = (p_values[idx] * ((m - rank) as f64)).clamp(0.0, 1.0);
        running_max = running_max.max(adj);
        out[idx] = running_max;
    }
    out
}

/// Statistical decision verdict for a paired comparison against baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateVerdict {
    Promote,
    Neutral,
    Inconclusive,
    Reject,
}

impl GateVerdict {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Promote => "promote",
            Self::Neutral => "neutral",
            Self::Inconclusive => "inconclusive",
            Self::Reject => "reject",
        }
    }
}

fn default_alpha() -> f64 {
    DEFAULT_ALPHA
}

fn default_resamples() -> usize {
    DEFAULT_BOOTSTRAP_RESAMPLES
}

/// Gate thresholds used by `eval compare` and `eval ablate`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CompareGatePolicy {
    #[serde(default = "default_alpha")]
    pub alpha: f64,
    #[serde(default = "default_resamples")]
    pub bootstrap_resamples: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_hard_gate_regressions: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_delta_pass_at_1_ci_low: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_cost_overhead_pct: Option<f64>,
}

impl Default for CompareGatePolicy {
    fn default() -> Self {
        Self {
            alpha: DEFAULT_ALPHA,
            bootstrap_resamples: DEFAULT_BOOTSTRAP_RESAMPLES,
            max_hard_gate_regressions: None,
            min_delta_pass_at_1_ci_low: None,
            max_cost_overhead_pct: None,
        }
    }
}

impl CompareGatePolicy {
    pub fn evaluate(
        &self,
        pass_at_1: Option<&BootstrapCi>,
        cost: Option<&BootstrapCi>,
        wall_s: Option<&BootstrapCi>,
        regressed_tasks: usize,
    ) -> GateVerdict {
        let Some(p1) = pass_at_1 else {
            return GateVerdict::Inconclusive;
        };
        if let Some(max_reg) = self.max_hard_gate_regressions {
            if regressed_tasks > max_reg {
                return GateVerdict::Reject;
            }
        }
        if let (Some(max_pct), Some(c)) = (self.max_cost_overhead_pct, cost) {
            if c.baseline > 0.0 {
                let pct = ((c.candidate - c.baseline) / c.baseline) * 100.0;
                if pct > max_pct {
                    return GateVerdict::Reject;
                }
            }
        }
        if p1.ci_high < 0.0 {
            return GateVerdict::Reject;
        }
        if p1.ci_low > 0.0 {
            return GateVerdict::Promote;
        }
        if let Some(bound) = self.min_delta_pass_at_1_ci_low {
            if p1.ci_low >= bound {
                let cost_win = cost.is_some_and(|c| c.ci_high < 0.0);
                let wall_win = wall_s.is_some_and(|w| w.ci_high < 0.0);
                if cost_win || wall_win {
                    return GateVerdict::Promote;
                }
                return GateVerdict::Neutral;
            }
        }
        if p1.ci_low == 0.0 && p1.ci_high == 0.0 && p1.delta == 0.0 {
            return GateVerdict::Neutral;
        }
        GateVerdict::Inconclusive
    }
}

/// Per-million-token USD pricing for a single model.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelPrice {
    pub input_per_million_usd: f64,
    pub cached_input_per_million_usd: f64,
    pub output_per_million_usd: f64,
    #[serde(default)]
    pub thought_per_million_usd: f64,
}

impl ModelPrice {
    pub fn validate(&self, label: &str) -> Result<(), String> {
        for (field, v) in [
            ("input_per_million_usd", self.input_per_million_usd),
            ("cached_input_per_million_usd", self.cached_input_per_million_usd),
            ("output_per_million_usd", self.output_per_million_usd),
            ("thought_per_million_usd", self.thought_per_million_usd),
        ] {
            if !v.is_finite() || v < 0.0 {
                return Err(format!(
                    "price schedule '{label}.{field}' must be finite and >= 0.0, got {v}"
                ));
            }
        }
        Ok(())
    }

    /// Computes estimated USD cost. `cached_input_tokens` is clamped to `input_tokens` so
    /// uncached input is `input_tokens - cached`.
    pub fn estimate_usd(
        &self,
        input_tokens: u64,
        cached_input_tokens: u64,
        output_tokens: u64,
        thought_tokens: u64,
    ) -> f64 {
        let cached = cached_input_tokens.min(input_tokens);
        let uncached = input_tokens - cached;
        ((uncached as f64) * self.input_per_million_usd
            + (cached as f64) * self.cached_input_per_million_usd
            + (output_tokens as f64) * self.output_per_million_usd
            + (thought_tokens as f64) * self.thought_per_million_usd)
            / 1_000_000.0
    }
}

fn default_currency() -> String {
    "USD".into()
}

/// Versioned, pinned token-to-USD price schedule for providers that omit or zero-report USD cost.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceSchedule {
    pub schema_version: u32,
    #[serde(default = "default_currency")]
    pub currency: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<ModelPrice>,
    #[serde(default)]
    pub models: BTreeMap<String, ModelPrice>,
    #[serde(skip)]
    pub sha256: Option<String>,
}

/// Attributed trial cost paired with `impromptu_core` provenance enums.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AttributedCost {
    pub cost_usd: Option<f64>,
    pub usage_cost_source: UsageCostSource,
    pub cost_source: CostSource,
}

impl PriceSchedule {
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let raw = std::str::from_utf8(&bytes)
            .map_err(|e| format!("price schedule {} is not valid UTF-8: {e}", path.display()))?;
        let mut sched = Self::parse_str(raw)?;
        sched.sha256 = Some(sha256_hex(&bytes));
        Ok(sched)
    }

    pub fn parse_str(raw: &str) -> Result<Self, String> {
        let mut sched: Self =
            toml::from_str(raw).map_err(|e| format!("invalid price schedule TOML: {e}"))?;
        sched.validate()?;
        sched.sha256 = Some(sha256_hex(raw.as_bytes()));
        Ok(sched)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != PRICE_SCHEDULE_SCHEMA_VERSION {
            return Err(format!(
                "unsupported price schedule schema_version {} (expected {PRICE_SCHEDULE_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        if self.currency != "USD" {
            return Err(format!(
                "unsupported price schedule currency '{}' (expected 'USD')",
                self.currency
            ));
        }
        if let Some(ref def) = self.default {
            def.validate("default")?;
        }
        for (model, price) in &self.models {
            if model.trim().is_empty() {
                return Err("price schedule model id must not be empty".into());
            }
            price.validate(model)?;
        }
        Ok(())
    }

    pub fn price_for(&self, model_id: &str) -> Option<&ModelPrice> {
        self.models.get(model_id).or(self.default.as_ref())
    }

    pub fn estimate_cost_usd(
        &self,
        model_id: &str,
        input_tokens: u64,
        cached_input_tokens: u64,
        output_tokens: u64,
        thought_tokens: u64,
    ) -> Option<f64> {
        self.price_for(model_id).map(|p| {
            p.estimate_usd(input_tokens, cached_input_tokens, output_tokens, thought_tokens)
        })
    }
}

/// Attributes USD cost to a single [`EvalRecord`], preserving positive provider-reported cost and
/// falling back to `schedule` when `cost_usd` is `None` or `0.0` despite non-zero token usage.
pub fn attribute_record_cost(
    rec: &EvalRecord,
    model_id_hint: Option<&str>,
    schedule: Option<&PriceSchedule>,
) -> AttributedCost {
    let tel = &rec.telemetry;
    let tok_in = tel.tokens_in.unwrap_or(0);
    let tok_cached = tel.tokens_cached.unwrap_or(0);
    let tok_out = tel.tokens_out.unwrap_or(0);
    let tok_thought = tel
        .tokens_thought
        .or_else(|| tel.quality.as_ref().and_then(|q| q.tokens_thought))
        .unwrap_or(0);
    let has_any_token_field = tel.tokens_in.is_some()
        || tel.tokens_cached.is_some()
        || tel.tokens_out.is_some()
        || tel.tokens_thought.is_some()
        || tel.quality.as_ref().is_some_and(|q| q.tokens_thought.is_some());
    let total_tokens = tok_in.saturating_add(tok_out).saturating_add(tok_thought);

    if let Some(c) = tel.cost_usd.filter(|v| v.is_finite() && *v > 0.0) {
        return AttributedCost {
            cost_usd: Some(c),
            usage_cost_source: rec.cost_source.unwrap_or(UsageCostSource::RuntimeReported),
            cost_source: CostSource::ProviderReported,
        };
    }

    if let Some(sched) = schedule {
        if has_any_token_field && (total_tokens > 0 || tel.cost_usd.is_none()) {
            let model = rec.model_id.as_deref().or(model_id_hint).unwrap_or("");
            let price =
                if model.is_empty() { sched.default.as_ref() } else { sched.price_for(model) };
            if let Some(p) = price {
                return AttributedCost {
                    cost_usd: Some(p.estimate_usd(tok_in, tok_cached, tok_out, tok_thought)),
                    usage_cost_source: UsageCostSource::PriceSchedule,
                    cost_source: CostSource::Estimated,
                };
            }
        }
    }

    if tel.cost_usd == Some(0.0) && total_tokens == 0 {
        return AttributedCost {
            cost_usd: Some(0.0),
            usage_cost_source: UsageCostSource::RuntimeReported,
            cost_source: CostSource::ProviderReported,
        };
    }

    AttributedCost {
        cost_usd: tel.cost_usd.filter(|v| v.is_finite() && *v >= 0.0),
        usage_cost_source: UsageCostSource::Unknown,
        cost_source: CostSource::Unknown,
    }
}

/// Input point for Pareto frontier calculation (maximize `score`, minimize `cost_usd` / `wall_s`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParetoPoint {
    pub arm_id: String,
    pub score: f64,
    pub cost_usd: Option<f64>,
    pub wall_s: Option<f64>,
    pub cost_per_accepted_task: Option<f64>,
    pub tokens_per_accepted_task: Option<f64>,
}

/// Output entry for a 2D or 3D Pareto frontier evaluation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParetoEntry {
    pub arm_id: String,
    pub score: f64,
    pub metric: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_s: Option<f64>,
    /// `false` when the arm is missing a required finite metric (never falsely marked optimal).
    pub ranked: bool,
    pub pareto_optimal: bool,
    pub dominated_by: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_per_accepted_task: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_accepted_task: Option<f64>,
    /// Marginal `metric` increase per `+1` percentage point (`0.01`) of `score` over the
    /// immediately cheaper 2D frontier neighbor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marginal_per_pp: Option<f64>,
}

/// Computes the exact 2D non-dominated frontier maximizing `score` and minimizing `metric_fn(p)`.
pub fn compute_pareto_frontier_2d(
    points: &[ParetoPoint],
    metric_fn: impl Fn(&ParetoPoint) -> Option<f64>,
) -> Vec<ParetoEntry> {
    let metrics: Vec<Option<f64>> = points
        .iter()
        .map(|p| metric_fn(p).filter(|v| v.is_finite() && p.score.is_finite()))
        .collect();
    let mut entries: Vec<ParetoEntry> = points
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let Some(mi) = metrics[i] else {
                return ParetoEntry {
                    arm_id: p.arm_id.clone(),
                    score: p.score,
                    metric: None,
                    cost_usd: p.cost_usd,
                    wall_s: p.wall_s,
                    ranked: false,
                    pareto_optimal: false,
                    dominated_by: Vec::new(),
                    cost_per_accepted_task: p.cost_per_accepted_task,
                    tokens_per_accepted_task: p.tokens_per_accepted_task,
                    marginal_per_pp: None,
                };
            };
            let mut dominated_by = Vec::new();
            for (j, q) in points.iter().enumerate() {
                if i == j {
                    continue;
                }
                let Some(mj) = metrics[j] else { continue };
                let at_least = q.score + PARETO_EPS >= p.score && mj <= mi + PARETO_EPS;
                let strictly = q.score > p.score + PARETO_EPS || mj + PARETO_EPS < mi;
                if at_least && strictly {
                    dominated_by.push(q.arm_id.clone());
                }
            }
            dominated_by.sort();
            ParetoEntry {
                arm_id: p.arm_id.clone(),
                score: p.score,
                metric: Some(mi),
                cost_usd: p.cost_usd,
                wall_s: p.wall_s,
                ranked: true,
                pareto_optimal: dominated_by.is_empty(),
                dominated_by,
                cost_per_accepted_task: p.cost_per_accepted_task,
                tokens_per_accepted_task: p.tokens_per_accepted_task,
                marginal_per_pp: None,
            }
        })
        .collect();

    let mut frontier: Vec<usize> =
        entries.iter().enumerate().filter(|(_, e)| e.pareto_optimal).map(|(i, _)| i).collect();
    frontier.sort_by(|&a, &b| {
        entries[a]
            .metric
            .unwrap_or(0.0)
            .total_cmp(&entries[b].metric.unwrap_or(0.0))
            .then_with(|| entries[a].score.total_cmp(&entries[b].score))
            .then_with(|| entries[a].arm_id.cmp(&entries[b].arm_id))
    });
    for win in frontier.windows(2) {
        let (prev, cur) = (win[0], win[1]);
        let d_pp = (entries[cur].score - entries[prev].score) * 100.0;
        if d_pp > PARETO_EPS {
            let d_m = entries[cur].metric.unwrap_or(0.0) - entries[prev].metric.unwrap_or(0.0);
            entries[cur].marginal_per_pp = Some(d_m / d_pp);
        }
    }
    entries
}

/// Computes the exact 3D non-dominated frontier maximizing `score` and minimizing both
/// `cost_usd` and `wall_s`.
pub fn compute_pareto_frontier_3d(points: &[ParetoPoint]) -> Vec<ParetoEntry> {
    let valid = |p: &ParetoPoint| {
        if !p.score.is_finite() {
            return None;
        }
        p.cost_usd.filter(|v| v.is_finite()).zip(p.wall_s.filter(|v| v.is_finite()))
    };
    points
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let Some((ci, wi)) = valid(p) else {
                return ParetoEntry {
                    arm_id: p.arm_id.clone(),
                    score: p.score,
                    metric: None,
                    cost_usd: p.cost_usd,
                    wall_s: p.wall_s,
                    ranked: false,
                    pareto_optimal: false,
                    dominated_by: Vec::new(),
                    cost_per_accepted_task: p.cost_per_accepted_task,
                    tokens_per_accepted_task: p.tokens_per_accepted_task,
                    marginal_per_pp: None,
                };
            };
            let mut dominated_by = Vec::new();
            for (j, q) in points.iter().enumerate() {
                if i == j {
                    continue;
                }
                let Some((cj, wj)) = valid(q) else { continue };
                let at_least = q.score + PARETO_EPS >= p.score
                    && cj <= ci + PARETO_EPS
                    && wj <= wi + PARETO_EPS;
                let strictly =
                    q.score > p.score + PARETO_EPS || cj + PARETO_EPS < ci || wj + PARETO_EPS < wi;
                if at_least && strictly {
                    dominated_by.push(q.arm_id.clone());
                }
            }
            dominated_by.sort();
            ParetoEntry {
                arm_id: p.arm_id.clone(),
                score: p.score,
                metric: Some(ci),
                cost_usd: Some(ci),
                wall_s: Some(wi),
                ranked: true,
                pareto_optimal: dominated_by.is_empty(),
                dominated_by,
                cost_per_accepted_task: p.cost_per_accepted_task,
                tokens_per_accepted_task: p.tokens_per_accepted_task,
                marginal_per_pp: None,
            }
        })
        .collect()
}
