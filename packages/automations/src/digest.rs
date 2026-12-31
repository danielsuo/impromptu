//! Coalescing dedup-key & bounded digest-window accumulator for `packages/automations/`.

use serde_json::Value;
use std::collections::{BTreeMap, HashMap, VecDeque};

pub const DEFAULT_MAX_DIGEST_ITEMS: usize = 32;
pub const MAX_MAX_DIGEST_ITEMS: usize = 256;
pub const DEFAULT_MAX_DIGEST_BYTES: usize = 8 * 1024;
pub const MIN_MAX_DIGEST_BYTES: usize = 256;
pub const MAX_DIRECT_DEDUP_ENTRIES: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestConfig {
    pub window_ms: u64,
    pub max_items: usize,
    pub max_bytes: usize,
}

impl DigestConfig {
    pub fn from_job(
        digest_window_ms: Option<u64>,
        max_digest_items: Option<usize>,
        max_digest_bytes: Option<usize>,
    ) -> Self {
        Self {
            window_ms: digest_window_ms.unwrap_or(0),
            max_items: max_digest_items
                .unwrap_or(DEFAULT_MAX_DIGEST_ITEMS)
                .clamp(1, MAX_MAX_DIGEST_ITEMS),
            max_bytes: max_digest_bytes
                .unwrap_or(DEFAULT_MAX_DIGEST_BYTES)
                .max(MIN_MAX_DIGEST_BYTES),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestEntry {
    pub dedup_key: String,
    pub count: u64,
    pub latest_text: String,
    pub first_seen_ms: u64,
    pub last_seen_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestBatch {
    pub tenant_id: String,
    pub job: String,
    pub dedup_key: String,
    pub total_count: u64,
    pub unique_keys: usize,
    pub dropped_count: u64,
    pub window_ms: u64,
    pub text: String,
}

#[derive(Debug)]
struct JobWindow {
    tenant_id: String,
    job: String,
    window_started_ms: u64,
    cfg: DigestConfig,
    total_count: u64,
    dropped_count: u64,
    entries: BTreeMap<String, DigestEntry>,
}

#[derive(Debug, Default)]
pub struct DigestBuffer {
    windows: BTreeMap<String, JobWindow>,
    direct_fingerprints: HashMap<String, u64>,
    direct_order: VecDeque<String>,
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn scope_window_key(tenant_id: &str, job: &str) -> String {
    format!("{tenant_id}\0{job}")
}

impl DigestBuffer {
    pub fn push(&mut self, job: &str, dedup_key: &str, text: &str, now_ms: u64, cfg: DigestConfig) {
        self.push_scoped("default", job, dedup_key, text, now_ms, cfg);
    }

    pub fn push_scoped(
        &mut self,
        tenant_id: &str,
        job: &str,
        dedup_key: &str,
        text: &str,
        now_ms: u64,
        cfg: DigestConfig,
    ) {
        let skey = scope_window_key(tenant_id, job);
        let win = self
            .windows
            .entry(skey)
            .or_insert_with(|| JobWindow {
                tenant_id: tenant_id.to_string(),
                job: job.to_string(),
                window_started_ms: now_ms,
                cfg: cfg.clone(),
                total_count: 0,
                dropped_count: 0,
                entries: BTreeMap::new(),
            });
        win.cfg = cfg;
        win.total_count = win.total_count.saturating_add(1);
        if let Some(existing) = win.entries.get_mut(dedup_key) {
            existing.count = existing.count.saturating_add(1);
            existing.latest_text = text.trim().to_string();
            existing.last_seen_ms = now_ms;
        } else if win.entries.len() < win.cfg.max_items {
            win.entries.insert(
                dedup_key.to_string(),
                DigestEntry {
                    dedup_key: dedup_key.to_string(),
                    count: 1,
                    latest_text: text.trim().to_string(),
                    first_seen_ms: now_ms,
                    last_seen_ms: now_ms,
                },
            );
        } else {
            win.dropped_count = win.dropped_count.saturating_add(1);
        }
    }

    /// Suppresses consecutive identical payloads sharing the same `dedup_key` when no digest window
    /// is active using a bounded FIFO fingerprint cache. Returns `true` if novel.
    pub fn accept_direct(&mut self, job: &str, dedup_key: &str, text: &str) -> bool {
        self.accept_direct_scoped("default", job, dedup_key, text)
    }

    pub fn would_accept_direct_scoped(
        &self,
        tenant_id: &str,
        job: &str,
        dedup_key: &str,
        text: &str,
    ) -> bool {
        let composite = format!("{tenant_id}\0{job}\0{dedup_key}");
        let fp = fnv1a64(text.trim().as_bytes());
        self.direct_fingerprints.get(&composite) != Some(&fp)
    }

    pub fn accept_direct_scoped(
        &mut self,
        tenant_id: &str,
        job: &str,
        dedup_key: &str,
        text: &str,
    ) -> bool {
        let composite = format!("{tenant_id}\0{job}\0{dedup_key}");
        let fp = fnv1a64(text.trim().as_bytes());
        if self.direct_fingerprints.get(&composite) == Some(&fp) {
            return false;
        }
        if !self.direct_fingerprints.contains_key(&composite) {
            while self.direct_fingerprints.len() >= MAX_DIRECT_DEDUP_ENTRIES {
                let Some(oldest) = self.direct_order.pop_front() else {
                    break;
                };
                self.direct_fingerprints.remove(&oldest);
            }
            self.direct_order.push_back(composite.clone());
        }
        self.direct_fingerprints.insert(composite, fp);
        true
    }

    pub fn clear_scope(&mut self, tenant_id: &str, job: &str) {
        self.windows.remove(&scope_window_key(tenant_id, job));
        let prefix = format!("{tenant_id}\0{job}\0");
        self.direct_fingerprints.retain(|k, _| !k.starts_with(&prefix));
        self.direct_order.retain(|k| !k.starts_with(&prefix));
    }

    pub fn next_deadline_ms(&self) -> Option<u64> {
        self.windows
            .values()
            .map(|w| w.window_started_ms.saturating_add(w.cfg.window_ms))
            .min()
    }

    pub fn flush_due(&mut self, now_ms: u64) -> Vec<DigestBatch> {
        let due_keys: Vec<String> = self
            .windows
            .iter()
            .filter(|(_, w)| now_ms.saturating_sub(w.window_started_ms) >= w.cfg.window_ms)
            .map(|(k, _)| k.clone())
            .collect();
        let mut out = Vec::with_capacity(due_keys.len());
        for skey in due_keys {
            if let Some(win) = self.windows.remove(&skey) {
                if let Some(batch) = finalize_window(win) {
                    out.push(batch);
                }
            }
        }
        out
    }
}

fn finalize_window(win: JobWindow) -> Option<DigestBatch> {
    if win.entries.is_empty() {
        return None;
    }
    let tenant_id = win.tenant_id;
    let job = win.job;
    let unique_keys = win.entries.len();
    let single_key = if unique_keys == 1 {
        win.entries
            .keys()
            .next()
            .cloned()
            .unwrap_or_else(|| job.clone())
    } else {
        job.clone()
    };
    let mut lines = Vec::with_capacity(unique_keys + 2);
    lines.push(format!(
        "[cron digest: {job} | {} signal(s), {unique_keys} key(s), window {}ms]",
        win.total_count, win.cfg.window_ms
    ));
    for entry in win.entries.values() {
        let one_line = entry.latest_text.replace('\n', " ");
        lines.push(format!(
            "- [x{}] {}: {}",
            entry.count, entry.dedup_key, one_line
        ));
    }
    if win.dropped_count > 0 {
        lines.push(format!(
            "(+{} additional distinct keys dropped)",
            win.dropped_count
        ));
    }
    let text = truncate_utf8_bytes(&lines.join("\n"), win.cfg.max_bytes);
    Some(DigestBatch {
        tenant_id,
        job,
        dedup_key: single_key,
        total_count: win.total_count,
        unique_keys,
        dropped_count: win.dropped_count,
        window_ms: win.cfg.window_ms,
        text,
    })
}

pub fn resolve_dedup_key(
    template: Option<&str>,
    job: &str,
    text: &str,
    payload: Option<&Value>,
) -> String {
    let Some(raw) = template.map(str::trim).filter(|s| !s.is_empty()) else {
        return job.to_string();
    };
    let first_line = text.lines().next().unwrap_or("").trim();
    let mut out = raw.replace("{job}", job).replace("{line}", first_line);
    let parsed_text_json: Option<Value> = if payload.is_none() && out.contains('{') {
        serde_json::from_str(text.trim()).ok()
    } else {
        None
    };
    if let Some(obj) = payload
        .or(parsed_text_json.as_ref())
        .and_then(Value::as_object)
    {
        for (k, v) in obj {
            let placeholder = format!("{{{k}}}");
            if out.contains(&placeholder) {
                let rep = match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                out = out.replace(&placeholder, &rep);
            }
        }
    }
    out
}

pub fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    let mut end = max_bytes.min(input.len());
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    let probe = format!("\n...[digest truncated: {end} of {} bytes]", input.len());
    let budget = max_bytes.saturating_sub(probe.len());
    let mut cut = budget.min(end);
    while cut > 0 && !input.is_char_boundary(cut) {
        cut -= 1;
    }
    let suffix = format!("\n...[digest truncated: {cut} of {} bytes]", input.len());
    let mut out = String::with_capacity(cut + suffix.len());
    out.push_str(&input[..cut]);
    out.push_str(&suffix);
    out
}
