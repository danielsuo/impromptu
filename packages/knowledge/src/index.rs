//! Pure hybrid fuzzy search index hydrated from [`impromptu_core::state::StoreBackend`] and
//! incrementally synchronized via [`StoreBackendExt::events_since`].

use crate::memory::{effective_expires_at_ms, is_expired_at, StoredExpiry};
use impromptu_core::state::{Node, NodeQuery, StoreBackend, StoreBackendExt, StoreEventKind};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use strsim::damerau_levenshtein;

pub const ARTIFACT_NODE_KIND: &str = "artifact";
pub const ARTIFACT_VERSION_NODE_KIND: &str = "artifact_version";
pub const VISIBILITY_BOARD_TAG: &str = "visibility:board";
pub const VISIBILITY_OWNER_ONLY_TAG: &str = "visibility:owner_only";
pub const MAX_SNIPPET_CHARS: usize = 160;
pub const DEFAULT_SEARCH_LIMIT: usize = 20;
pub const MAX_SEARCH_LIMIT: usize = 200;

/// Returns `true` when `node` carries `visibility:owner_only` (in normalized node tags,
/// `body.tags`, or `body.visibility`). Fails closed when both `board` and `owner_only` appear.
pub fn is_node_owner_only(node: &Node) -> bool {
    node.tags
        .iter()
        .any(|t| t.trim().eq_ignore_ascii_case(VISIBILITY_OWNER_ONLY_TAG))
        || node
            .body
            .get("tags")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .any(|t| t.trim().eq_ignore_ascii_case(VISIBILITY_OWNER_ONLY_TAG))
            })
        || node
            .body
            .get("visibility")
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("owner_only"))
}

const W_TITLE: f64 = 4.0;
const W_TAGS: f64 = 3.0;
const W_SUMMARY: f64 = 2.0;
const W_BODY: f64 = 1.0;
const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;

#[derive(Debug, Clone, Default)]
pub struct SearchFilter {
    pub query: Option<String>,
    pub kinds: Vec<String>,
    pub tag: Option<String>,
    pub scope: Option<String>,
    pub author: Option<String>,
    pub since_ms: Option<i64>,
    pub now_ms: Option<i64>,
    pub include_owner_only: bool,
    pub limit: usize,
    pub offset: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct KnowledgeSearchHit {
    pub id: String,
    pub aux_ref: String,
    pub kind: String,
    pub format: String,
    pub scope: String,
    pub title: String,
    pub summary: String,
    pub version: u64,
    pub node_version: u64,
    pub author: String,
    pub tags: Vec<String>,
    pub links: Value,
    pub blob_id: Option<String>,
    pub user_facing: bool,
    pub created_ms: i64,
    pub updated_ms: i64,
    #[serde(default)]
    pub expires_at_ms: Option<i64>,
    #[serde(default)]
    pub expired: bool,
    pub score: f64,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SearchResultPage {
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
    pub has_more: bool,
    pub items: Vec<KnowledgeSearchHit>,
}

#[derive(Debug, Clone)]
struct FieldText {
    lower: String,
    tokens: Vec<String>,
    tf: BTreeMap<String, usize>,
    trigrams: BTreeSet<[char; 3]>,
}

impl FieldText {
    fn from_str(raw: &str) -> Self {
        let lower = raw.to_lowercase();
        let tokens = tokenize(&lower);
        let mut tf = BTreeMap::new();
        for tok in &tokens {
            *tf.entry(tok.clone()).or_insert(0) += 1;
        }
        let trigrams = char_trigrams(&lower);
        Self { lower, tokens, tf, trigrams }
    }
}

#[derive(Debug, Clone)]
pub struct IndexedKnowledge {
    pub id: String,
    pub kind: String,
    pub format: String,
    pub scope: String,
    pub title: String,
    pub summary: String,
    pub body: String,
    pub tags: Vec<String>,
    pub node_tags: Vec<String>,
    pub owner_only: bool,
    pub author: String,
    pub owner: String,
    pub version: u64,
    pub node_version: u64,
    pub blob_id: Option<String>,
    pub links: Value,
    pub user_facing: bool,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub stored_expiry: StoredExpiry,
    f_title: FieldText,
    f_tags: FieldText,
    f_summary: FieldText,
    f_body: FieldText,
    unique_tokens: BTreeSet<String>,
}

impl IndexedKnowledge {
    pub fn from_parts(node: &Node, latest_body: String) -> Self {
        let b = &node.body;
        let kind = b
            .get("artifact_kind")
            .and_then(Value::as_str)
            .or_else(|| node.tag_value("kind"))
            .unwrap_or("artifact")
            .trim()
            .to_ascii_lowercase();
        let format = b
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("markdown")
            .trim()
            .to_ascii_lowercase();
        let scope = b
            .get("scope")
            .and_then(Value::as_str)
            .or_else(|| node.tag_value("scope"))
            .unwrap_or(if kind == "decision" { "shared" } else { "board" })
            .trim()
            .to_ascii_lowercase();
        let title = b
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(&node.id)
            .to_string();
        let summary = b
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let version = b.get("artifact_version").and_then(Value::as_u64).unwrap_or(1);
        let author = b
            .get("author")
            .and_then(Value::as_str)
            .unwrap_or(&node.owner)
            .to_string();
        let tags: Vec<String> = b
            .get("tags")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let links = b.get("links").cloned().unwrap_or_else(|| json!({}));
        let blob_id = b
            .get("blob_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let user_facing = b.get("user_facing").and_then(Value::as_bool).unwrap_or(true);
        let created_ms = b
            .get("created_ms")
            .and_then(Value::as_i64)
            .unwrap_or(node.updated_at);
        let updated_ms = b
            .get("updated_ms")
            .and_then(Value::as_i64)
            .unwrap_or(node.updated_at);
        let stored_expiry = StoredExpiry::from_body(b);

        let mut tag_text = tags.join(" ");
        if !kind.is_empty() {
            tag_text.push(' ');
            tag_text.push_str(&kind);
        }
        if !scope.is_empty() {
            tag_text.push(' ');
            tag_text.push_str(&scope);
        }

        let f_title = FieldText::from_str(&title);
        let f_tags = FieldText::from_str(&tag_text);
        let f_summary = FieldText::from_str(&summary);
        let f_body = FieldText::from_str(&latest_body);

        let mut unique_tokens = BTreeSet::new();
        for f in [&f_title, &f_tags, &f_summary, &f_body] {
            for t in f.tf.keys() {
                unique_tokens.insert(t.clone());
            }
        }

        Self {
            id: node.id.clone(),
            kind,
            format,
            scope,
            title,
            summary,
            body: latest_body,
            tags,
            node_tags: node.tags.clone(),
            owner_only: is_node_owner_only(node),
            author,
            owner: node.owner.clone(),
            version,
            node_version: node.version,
            blob_id,
            links,
            user_facing,
            created_ms,
            updated_ms,
            stored_expiry,
            f_title,
            f_tags,
            f_summary,
            f_body,
            unique_tokens,
        }
    }

    fn fields(&self) -> [(&FieldText, f64); 4] {
        [
            (&self.f_title, W_TITLE),
            (&self.f_tags, W_TAGS),
            (&self.f_summary, W_SUMMARY),
            (&self.f_body, W_BODY),
        ]
    }
}

#[derive(Debug, Default)]
pub struct KnowledgeIndex {
    docs: BTreeMap<String, IndexedKnowledge>,
    doc_freq: BTreeMap<String, usize>,
    avg_lens: [f64; 4],
    last_seq: u64,
    hydrated: bool,
}

impl KnowledgeIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.docs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }

    pub fn docs(&self) -> impl Iterator<Item = &IndexedKnowledge> {
        self.docs.values()
    }

    pub fn ensure_synced(&mut self, store: &dyn StoreBackend) -> Result<(), String> {
        if !self.hydrated {
            self.hydrate(store)
        } else {
            self.sync(store)
        }
    }

    pub fn hydrate(&mut self, store: &dyn StoreBackend) -> Result<(), String> {
        let seq_before = store.head_seq()?;
        let nodes = store.node_query(NodeQuery {
            tags: vec![ARTIFACT_NODE_KIND.into()],
            limit: None,
            ..Default::default()
        })?;
        self.docs.clear();
        for node in nodes {
            if !node.deleted && node.has_tag(ARTIFACT_NODE_KIND) {
                let body = load_latest_body(store, &node)?;
                let doc = IndexedKnowledge::from_parts(&node, body);
                self.docs.insert(doc.id.clone(), doc);
            }
        }
        self.last_seq = seq_before;
        self.hydrated = true;
        self.recompute_stats();
        self.sync(store)?;
        Ok(())
    }

    pub fn sync(&mut self, store: &dyn StoreBackend) -> Result<(), String> {
        if !self.hydrated {
            return self.hydrate(store);
        }
        let mut changed = false;
        let result: Result<(), String> = (|| {
            loop {
                let events = store.events_since(self.last_seq, Some(500))?;
                if events.is_empty() {
                    break;
                }
                for ev in events {
                    if !ev.target.contains(':') {
                        match StoreEventKind::parse(&ev.kind) {
                            Some(StoreEventKind::NodeDeleted) => {
                                if self.docs.remove(&ev.target).is_some() {
                                    changed = true;
                                }
                            }
                            Some(
                                StoreEventKind::NodePut
                                | StoreEventKind::NodeTagsAdded
                                | StoreEventKind::NodeTagsRemoved,
                            ) => match store.node_get(&ev.target)? {
                                Some(node) if !node.deleted && node.has_tag(ARTIFACT_NODE_KIND) => {
                                    let body = load_latest_body(store, &node)?;
                                    self.docs.insert(
                                        node.id.clone(),
                                        IndexedKnowledge::from_parts(&node, body),
                                    );
                                    changed = true;
                                }
                                _ => {
                                    if self.docs.remove(&ev.target).is_some() {
                                        changed = true;
                                    }
                                }
                            },
                            _ => {}
                        }
                    }
                    self.last_seq = self.last_seq.max(ev.seq);
                }
            }
            Ok(())
        })();
        if changed {
            self.recompute_stats();
        }
        result
    }

    pub fn upsert_direct(&mut self, doc: IndexedKnowledge) {
        self.docs.insert(doc.id.clone(), doc);
        self.recompute_stats();
    }

    fn recompute_stats(&mut self) {
        self.doc_freq.clear();
        let mut sums = [0usize; 4];
        for doc in self.docs.values() {
            for tok in &doc.unique_tokens {
                *self.doc_freq.entry(tok.clone()).or_insert(0) += 1;
            }
            sums[0] += doc.f_title.tokens.len();
            sums[1] += doc.f_tags.tokens.len();
            sums[2] += doc.f_summary.tokens.len();
            sums[3] += doc.f_body.tokens.len();
        }
        let n = self.docs.len().max(1) as f64;
        for (i, sum) in sums.into_iter().enumerate() {
            self.avg_lens[i] = (sum as f64 / n).max(1.0);
        }
    }

    pub fn search(&self, filter: &SearchFilter) -> SearchResultPage {
        let limit = filter.limit.clamp(1, MAX_SEARCH_LIMIT);
        let offset = filter.offset;
        let query_trimmed = filter
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut scored: Vec<(f64, &IndexedKnowledge, String)> = Vec::new();
        match query_trimmed {
            None => {
                for doc in self.docs.values() {
                    if !matches_filters(doc, filter) {
                        continue;
                    }
                    let snip = truncate_chars(
                        if doc.summary.trim().is_empty() {
                            &doc.body
                        } else {
                            &doc.summary
                        },
                        MAX_SNIPPET_CHARS,
                    );
                    scored.push((0.0, doc, snip));
                }
                scored.sort_by(|a, b| {
                    b.1.updated_ms
                        .cmp(&a.1.updated_ms)
                        .then_with(|| b.1.id.cmp(&a.1.id))
                });
            }
            Some(q_raw) => {
                let q_lower = q_raw.to_lowercase();
                let q_tokens = tokenize(&q_lower);
                let q_trigrams = char_trigrams(&q_lower);
                let total_docs = self.docs.len().max(1) as f64;

                for doc in self.docs.values() {
                    if !matches_filters(doc, filter) {
                        continue;
                    }
                    if let Some(score) =
                        score_doc(doc, &q_lower, &q_tokens, &q_trigrams, total_docs, &self.doc_freq, &self.avg_lens)
                    {
                        let snip = build_snippet(doc, &q_lower, &q_tokens);
                        scored.push((score, doc, snip));
                    }
                }
                scored.sort_by(|a, b| {
                    b.0.total_cmp(&a.0)
                        .then_with(|| b.1.updated_ms.cmp(&a.1.updated_ms))
                        .then_with(|| b.1.id.cmp(&a.1.id))
                });
            }
        }

        let total = scored.len();
        let items: Vec<KnowledgeSearchHit> = scored
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(score, doc, snippet)| KnowledgeSearchHit {
                id: doc.id.clone(),
                aux_ref: format!("aux://{}", doc.id),
                kind: doc.kind.clone(),
                format: doc.format.clone(),
                scope: doc.scope.clone(),
                title: doc.title.clone(),
                summary: doc.summary.clone(),
                version: doc.version,
                node_version: doc.node_version,
                author: doc.author.clone(),
                tags: doc.tags.clone(),
                links: doc.links.clone(),
                blob_id: doc.blob_id.clone(),
                user_facing: doc.user_facing,
                created_ms: doc.created_ms,
                updated_ms: doc.updated_ms,
                expires_at_ms: effective_expires_at_ms(doc),
                expired: filter.now_ms.is_some_and(|now| is_expired_at(doc, now)),
                score,
                snippet,
            })
            .collect();
        let has_more = offset.saturating_add(items.len()) < total;
        SearchResultPage {
            total,
            offset,
            limit,
            has_more,
            items,
        }
    }
}

fn load_latest_body(store: &dyn StoreBackend, node: &Node) -> Result<String, String> {
    let latest_ver = node
        .body
        .get("artifact_version")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    let rev_id = format!("{}:v{latest_ver}", node.id);
    if let Some(rev) = store.node_get(&rev_id)? {
        if !rev.deleted && rev.has_tag(ARTIFACT_VERSION_NODE_KIND) {
            if let Some(s) = rev.body.get("body").and_then(Value::as_str) {
                return Ok(s.to_string());
            }
        }
    }
    Ok(node
        .body
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string())
}

fn matches_filters(doc: &IndexedKnowledge, filter: &SearchFilter) -> bool {
    if doc.owner_only && !filter.include_owner_only {
        return false;
    }
    if !filter.kinds.is_empty() && !filter.kinds.iter().any(|k| k == &doc.kind) {
        return false;
    }
    if let Some(ref tag) = filter.tag {
        if !doc.node_tags.iter().any(|t| t == tag) && !doc.tags.iter().any(|t| t == tag) {
            return false;
        }
    }
    if let Some(ref scope) = filter.scope {
        if &doc.scope != scope {
            return false;
        }
    }
    if let Some(ref author) = filter.author {
        if !doc.author.eq_ignore_ascii_case(author) && !doc.owner.eq_ignore_ascii_case(author) {
            return false;
        }
    }
    if let Some(since_ms) = filter.since_ms {
        if doc.updated_ms < since_ms {
            return false;
        }
    }
    true
}

fn idf(doc_freq: &BTreeMap<String, usize>, token: &str, total_docs: f64) -> f64 {
    let df = doc_freq.get(token).copied().unwrap_or(0) as f64;
    (1.0 + (total_docs - df + 0.5) / (df + 0.5)).ln().max(0.2)
}

fn max_edit_distance(token_char_len: usize) -> usize {
    if token_char_len <= 2 {
        0
    } else if token_char_len == 3 {
        1
    } else {
        2
    }
}

fn score_doc(
    doc: &IndexedKnowledge,
    q_lower: &str,
    q_tokens: &[String],
    q_trigrams: &BTreeSet<[char; 3]>,
    total_docs: f64,
    doc_freq: &BTreeMap<String, usize>,
    avg_lens: &[f64; 4],
) -> Option<f64> {
    let mut score = 0.0_f64;
    let mut has_strong_signal = false;

    // 1. Exact substring boost (weighted title > tags > summary > body).
    if q_lower.chars().count() >= 2 {
        for (idx, (field, weight)) in doc.fields().into_iter().enumerate() {
            if field.lower.contains(q_lower) {
                let base = if idx == 0 { 6.0 } else { weight * 1.5 };
                score += base;
                has_strong_signal = true;
            }
        }
        if doc.id.to_ascii_lowercase().contains(q_lower) {
            score += 5.0;
            has_strong_signal = true;
        }
    }

    // 2. Field-weighted BM25 + prefix + bounded Damerau-Levenshtein (<= 2).
    let fields = doc.fields();
    for qt in q_tokens {
        let qt_chars = qt.chars().count();
        let max_dist = max_edit_distance(qt_chars);
        let qt_idf = idf(doc_freq, qt, total_docs);

        for (idx, (field, weight)) in fields.iter().enumerate() {
            let dl = field.tokens.len().max(1) as f64;
            let avg_dl = avg_lens[idx].max(1.0);
            if let Some(&tf) = field.tf.get(qt) {
                let tf_f = tf as f64;
                let tf_norm =
                    (tf_f * (BM25_K1 + 1.0)) / (tf_f + BM25_K1 * (1.0 - BM25_B + BM25_B * dl / avg_dl));
                score += qt_idf * tf_norm * weight;
                has_strong_signal = true;
                continue;
            }

            if qt_chars >= 3 && field.tf.keys().any(|dt| dt.starts_with(qt)) {
                score += qt_idf * 0.55 * weight;
                has_strong_signal = true;
                continue;
            }

            if max_dist > 0 {
                let mut best_fuzzy: Option<(usize, &str)> = None;
                for dt in field.tf.keys() {
                    let dt_chars = dt.chars().count();
                    if qt_chars.abs_diff(dt_chars) > max_dist {
                        continue;
                    }
                    let dist = damerau_levenshtein(qt, dt);
                    if dist >= 1 && dist <= max_dist {
                        match best_fuzzy {
                            None => best_fuzzy = Some((dist, dt.as_str())),
                            Some((bd, _)) if dist < bd => best_fuzzy = Some((dist, dt.as_str())),
                            _ => {}
                        }
                    }
                }
                if let Some((dist, matched_dt)) = best_fuzzy {
                    let dt_idf = idf(doc_freq, matched_dt, total_docs);
                    let sim = 1.0 / (1.0 + dist as f64);
                    score += dt_idf * sim * 0.65 * weight;
                    has_strong_signal = true;
                }
            }
        }
    }

    // 3. Character-trigram Jaccard + query containment across fields.
    if !q_trigrams.is_empty() {
        let mut best_tri_overlap = 0.0_f64;
        for (field, weight) in fields {
            if field.trigrams.is_empty() {
                continue;
            }
            let inter = q_trigrams.intersection(&field.trigrams).count() as f64;
            if inter == 0.0 {
                continue;
            }
            let union = (q_trigrams.len() + field.trigrams.len()) as f64 - inter;
            let jaccard = if union > 0.0 { inter / union } else { 0.0 };
            let containment = inter / (q_trigrams.len() as f64);
            best_tri_overlap = best_tri_overlap.max(containment);
            let tri_component = (0.45 * jaccard + 0.55 * containment) * weight * 1.5;
            if containment >= 0.35 || jaccard >= 0.20 {
                score += tri_component;
            }
        }
        if best_tri_overlap >= 0.50 {
            has_strong_signal = true;
        }
    }

    (has_strong_signal && score > 0.0).then_some(score)
}

pub fn tokenize(lower: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for ch in lower.chars() {
        if ch.is_alphanumeric() {
            cur.push(ch);
        } else if !cur.is_empty() {
            tokens.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

pub fn char_trigrams(lower: &str) -> BTreeSet<[char; 3]> {
    let mut set = BTreeSet::new();
    for word in tokenize(lower) {
        let mut chars = Vec::with_capacity(word.chars().count() + 2);
        chars.push('^');
        chars.extend(word.chars());
        chars.push('$');
        for win in chars.windows(3) {
            set.insert([win[0], win[1], win[2]]);
        }
    }
    set
}

fn build_snippet(doc: &IndexedKnowledge, q_lower: &str, q_tokens: &[String]) -> String {
    let candidates = [&doc.body, &doc.summary, &doc.title];
    for text in candidates {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(snip) = highlight_best_window(trimmed, q_lower, q_tokens) {
            return snip;
        }
    }
    truncate_chars(
        if !doc.summary.trim().is_empty() {
            doc.summary.trim()
        } else if !doc.body.trim().is_empty() {
            doc.body.trim()
        } else {
            doc.title.trim()
        },
        MAX_SNIPPET_CHARS,
    )
}

fn highlight_best_window(text: &str, q_lower: &str, q_tokens: &[String]) -> Option<String> {
    let text_lower = text.to_lowercase();
    let match_range = find_best_match_range(text, &text_lower, q_lower, q_tokens)?;

    // Center a window of at most 140 chars around the matched range, reserving room for `**` + `...`.
    let total_chars = text.chars().count();
    let match_char_start = text[..match_range.0].chars().count();
    let match_char_end = text[..match_range.1].chars().count();

    let budget = MAX_SNIPPET_CHARS.saturating_sub(12);
    let win_start = match_char_start.saturating_sub(budget / 3);
    let win_end = (win_start + budget).min(total_chars);
    let win_start = if win_end == total_chars {
        total_chars.saturating_sub(budget)
    } else {
        win_start
    };

    let prefix_dots = if win_start > 0 { "..." } else { "" };
    let suffix_dots = if win_end < total_chars { "..." } else { "" };

    let byte_start = char_to_byte_idx(text, win_start);
    let byte_end = char_to_byte_idx(text, win_end);
    let hl_start = match_range.0.clamp(byte_start, byte_end);
    let hl_end = match_range.1.clamp(hl_start, byte_end);

    let before = text[byte_start..hl_start].replace('\n', " ");
    let matched = text[hl_start..hl_end].replace('\n', " ");
    let after = text[hl_end..byte_end].replace('\n', " ");

    let mut out = if matched.is_empty() || match_char_end <= win_start || match_char_start >= win_end {
        format!("{prefix_dots}{}{suffix_dots}", text[byte_start..byte_end].replace('\n', " "))
    } else {
        format!("{prefix_dots}{before}**{matched}**{after}{suffix_dots}")
    };
    if out.chars().count() > MAX_SNIPPET_CHARS {
        out = truncate_chars(&out, MAX_SNIPPET_CHARS);
    }
    Some(out)
}

fn find_best_match_range(
    orig: &str,
    lower: &str,
    q_lower: &str,
    q_tokens: &[String],
) -> Option<(usize, usize)> {
    // Only index into `orig` at identical char offsets if `lower` preserves byte lengths,
    // otherwise map char positions safely.
    if lower.len() == orig.len() {
        if let Some(pos) = lower.find(q_lower) {
            let end = pos + q_lower.len();
            if orig.is_char_boundary(pos) && orig.is_char_boundary(end) {
                return Some((pos, end));
            }
        }
        for qt in q_tokens {
            if let Some(pos) = lower.find(qt.as_str()) {
                let end = pos + qt.len();
                if orig.is_char_boundary(pos) && orig.is_char_boundary(end) {
                    return Some((pos, end));
                }
            }
        }
    }

    // Fallback: scan alphanumeric word spans in `orig` for exact, prefix, or DL <= 2 matches.
    let mut best: Option<(usize, (usize, usize))> = None;
    for (start, end, word) in word_spans(orig) {
        let wl = word.to_lowercase();
        let wl_chars = wl.chars().count();
        for qt in q_tokens {
            let qt_chars = qt.chars().count();
            if wl == *qt {
                return Some((start, end));
            }
            if qt_chars >= 3 && wl.starts_with(qt) {
                match best {
                    None => best = Some((0, (start, end))),
                    Some((d, _)) if d > 0 => best = Some((0, (start, end))),
                    _ => {}
                }
                continue;
            }
            let max_d = max_edit_distance(qt_chars);
            if max_d > 0 && qt_chars.abs_diff(wl_chars) <= max_d {
                let d = damerau_levenshtein(qt, &wl);
                if d <= max_d {
                    match best {
                        None => best = Some((d, (start, end))),
                        Some((bd, _)) if d < bd => best = Some((d, (start, end))),
                        _ => {}
                    }
                }
            }
        }
    }
    best.map(|(_, span)| span)
}

fn word_spans(s: &str) -> Vec<(usize, usize, &str)> {
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, ch) in s.char_indices() {
        if ch.is_alphanumeric() {
            if start.is_none() {
                start = Some(idx);
            }
        } else if let Some(st) = start.take() {
            spans.push((st, idx, &s[st..idx]));
        }
    }
    if let Some(st) = start {
        spans.push((st, s.len(), &s[st..]));
    }
    spans
}

fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map_or(s.len(), |(b, _)| b)
}

pub fn truncate_chars(raw: &str, max_chars: usize) -> String {
    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = flat.chars().count();
    if count <= max_chars {
        return flat;
    }
    if max_chars <= 3 {
        return flat.chars().take(max_chars).collect();
    }
    let keep: String = flat.chars().take(max_chars - 3).collect();
    format!("{keep}...")
}
