//! Presence-aware idle backoff and deterministic/model-assisted auto-title helpers for `packages/automations/`.

use crate::CronJobConfig;
use crate::trigger::DEFAULT_TENANT_ID;
use impromptu_core::agent::{Message, Model, StreamChunk};
use impromptu_core::pkg::runtime::opt_trimmed;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use tokio_util::sync::CancellationToken;

pub const DEFAULT_IDLE_BACKOFF_MULTIPLIER: u64 = 2;
pub const DEFAULT_MAX_IDLE_BACKOFF_SECS: u64 = 3600;
pub const DEFAULT_STALE_PRESENCE_MS: u64 = 300_000;
pub const DEFAULT_AUTO_TITLE_MAX_CHARS: usize = 60;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PresenceState {
    pub active: bool,
    pub active_clients: usize,
    pub last_active_ms: u64,
    pub updated_ms: u64,
    pub idle_streak: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub job_idle_streaks: BTreeMap<String, u32>,
}

impl PresenceState {
    pub fn is_active(&self, now_ms: u64, stale_ms: u64) -> bool {
        if !self.active && self.active_clients == 0 {
            return false;
        }
        if self.last_active_ms == 0 {
            return true;
        }
        now_ms.saturating_sub(self.last_active_ms) <= stale_ms.max(1)
    }

    pub fn streak_for(&self, job_name: &str) -> u32 {
        if self.job_idle_streaks.is_empty() {
            self.idle_streak
        } else {
            self.job_idle_streaks.get(job_name).copied().unwrap_or(0)
        }
    }

    pub fn note_idle(&mut self, job_name: &str) {
        let entry = self.job_idle_streaks.entry(job_name.to_string()).or_insert(0);
        *entry = entry.saturating_add(1);
        self.idle_streak = self.job_idle_streaks.values().copied().max().unwrap_or(0);
    }

    pub fn record(&mut self, active: bool, active_clients: Option<usize>, ts_ms: u64, now_ms: u64) {
        self.active = active;
        self.active_clients = active_clients.unwrap_or(usize::from(active));
        self.updated_ms = now_ms;
        if active || self.active_clients > 0 {
            self.last_active_ms = ts_ms;
            self.idle_streak = 0;
            self.job_idle_streaks.clear();
        }
    }

    pub fn update_from_signal(&mut self, payload: &Value, now_ms: u64) -> bool {
        if !is_presence_signal(payload) {
            return false;
        }
        let p = payload.get("presence").filter(|v| v.is_object()).unwrap_or(payload);
        let clients = p
            .get("active_clients")
            .or_else(|| p.get("clients"))
            .and_then(Value::as_u64)
            .map(|v| v as usize);
        let explicit = p.get("active").and_then(Value::as_bool);
        let active = explicit.unwrap_or_else(|| clients.unwrap_or(0) > 0);
        let ts_ms = p
            .get("last_seen_ms")
            .or_else(|| p.get("last_active_ms"))
            .or_else(|| p.get("ts_ms"))
            .and_then(Value::as_u64)
            .unwrap_or(now_ms);
        self.record(active, clients, ts_ms, now_ms);
        true
    }
}

pub fn is_presence_signal(payload: &Value) -> bool {
    payload
        .get("kind")
        .or_else(|| payload.get("action"))
        .and_then(Value::as_str)
        .is_some_and(|k| k.eq_ignore_ascii_case("presence"))
        || payload.get("presence").is_some_and(|v| v.is_object())
}

pub(crate) fn presence_streak_key(job: &CronJobConfig) -> String {
    match job.tenant_id.as_deref() {
        Some(t) if !t.is_empty() && t != DEFAULT_TENANT_ID => format!("{t}:{}", job.name),
        _ => job.name.clone(),
    }
}

pub fn effective_interval_secs(
    base_secs: u64,
    job: &CronJobConfig,
    presence: &PresenceState,
    now_ms: u64,
) -> u64 {
    let base = base_secs.max(1);
    if !job.presence_aware || job.urgent {
        return base;
    }
    let stale_ms = job.stale_presence_ms.unwrap_or(DEFAULT_STALE_PRESENCE_MS);
    if presence.is_active(now_ms, stale_ms) {
        return base;
    }
    let mult = job.idle_backoff_multiplier.unwrap_or(DEFAULT_IDLE_BACKOFF_MULTIPLIER).max(1);
    let max_secs = job.max_idle_backoff_secs.unwrap_or(DEFAULT_MAX_IDLE_BACKOFF_SECS).max(base);
    let streak = presence.streak_for(&presence_streak_key(job)).min(16);
    let factor = mult.saturating_pow(streak);
    base.saturating_mul(factor).min(max_secs)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoTitleRequest {
    pub existing_title: Option<String>,
    pub text: Option<String>,
    pub messages: Vec<Message>,
    pub max_chars: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoTitleSource {
    SkippedExisting,
    Heuristic,
    Model,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoTitleResult {
    pub title: String,
    pub source: AutoTitleSource,
    pub skipped_existing: bool,
}

fn clean_title_text(raw: &str, max_chars: usize) -> String {
    let mut s = raw
        .replace('\0', " ")
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("```"))
        .unwrap_or("")
        .trim_start_matches(['#', '>', '*', '-', ' '])
        .replace('`', "");
    for prefix in [
        "please ",
        "can you ",
        "could you ",
        "help me ",
        "i want to ",
        "let's ",
    ] {
        if s.get(..prefix.len()).is_some_and(|h| h.eq_ignore_ascii_case(prefix)) {
            s = s[prefix.len()..].trim_start().to_string();
            break;
        }
    }
    let clause = s
        .split(['\n', '\r'])
        .next()
        .unwrap_or("")
        .split(". ")
        .next()
        .unwrap_or("")
        .trim()
        .trim_end_matches(['.', ':', ';', ',']);
    let collapsed: String = clause.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let budget = max_chars.saturating_sub(3);
    let mut cut = String::new();
    for word in collapsed.split_whitespace() {
        let next_len = if cut.is_empty() {
            word.chars().count()
        } else {
            cut.chars().count() + 1 + word.chars().count()
        };
        if next_len > budget {
            break;
        }
        if !cut.is_empty() {
            cut.push(' ');
        }
        cut.push_str(word);
    }
    if cut.is_empty() {
        cut = collapsed.chars().take(budget).collect();
    }
    format!("{cut}...")
}

fn extract_title_source_text(req: &AutoTitleRequest) -> Option<String> {
    opt_trimmed(req.text.as_deref())
        .or_else(|| {
            req.messages
                .iter()
                .filter(|m| m.role == "user")
                .find_map(|m| opt_trimmed(Some(&m.content)))
        })
        .or_else(|| {
            req.messages
                .iter()
                .filter(|m| m.role != "system")
                .find_map(|m| opt_trimmed(Some(&m.content)))
        })
}

pub fn generate_cheap_title(req: &AutoTitleRequest) -> Result<AutoTitleResult, String> {
    if let Some(existing) = opt_trimmed(req.existing_title.as_deref()) {
        return Ok(AutoTitleResult {
            title: existing,
            source: AutoTitleSource::SkippedExisting,
            skipped_existing: true,
        });
    }
    let raw = extract_title_source_text(req)
        .ok_or_else(|| "auto_title requires non-empty text or messages".to_string())?;
    let max_chars = req.max_chars.unwrap_or(DEFAULT_AUTO_TITLE_MAX_CHARS).clamp(12, 160);
    let title = clean_title_text(&raw, max_chars);
    if title.is_empty() {
        return Err("auto_title produced an empty title".into());
    }
    Ok(AutoTitleResult { title, source: AutoTitleSource::Heuristic, skipped_existing: false })
}

pub async fn auto_title(
    req: &AutoTitleRequest,
    model: Option<&dyn Model>,
    cancel: CancellationToken,
) -> Result<AutoTitleResult, String> {
    if let Some(existing) = opt_trimmed(req.existing_title.as_deref()) {
        return Ok(AutoTitleResult {
            title: existing,
            source: AutoTitleSource::SkippedExisting,
            skipped_existing: true,
        });
    }
    let fallback = generate_cheap_title(req)?;
    let Some(m) = model else {
        return Ok(fallback);
    };
    if cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    let snippet_src = extract_title_source_text(req).unwrap_or_else(|| fallback.title.clone());
    let snippet: String = snippet_src.chars().take(1200).collect();
    let max_chars = req.max_chars.unwrap_or(DEFAULT_AUTO_TITLE_MAX_CHARS).clamp(12, 160);
    let msgs = [
        Message {
            role: "system".into(),
            content: "Generate a concise 3-7 word thread title. Output only the title text.".into(),
            ..Default::default()
        },
        Message::user(snippet),
    ];
    let mut sink = |_c: StreamChunk| {};
    let reply = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err("cancelled".into()),
        res = m.complete(&msgs, &[], &mut sink) => res,
    };
    if let Ok(rep) = reply {
        let cleaned = clean_title_text(&rep.text, max_chars);
        if !cleaned.is_empty() {
            return Ok(AutoTitleResult {
                title: cleaned,
                source: AutoTitleSource::Model,
                skipped_existing: false,
            });
        }
    }
    Ok(fallback)
}
