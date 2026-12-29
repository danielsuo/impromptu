//! `/context` breakdown and `/compact [focus]` helpers for `impromptu_compaction`.

use crate::strategies::{
    attach_archive_pointer, bound_checkpoint_summary, collect_pinned_notes,
    extract_trusted_marker_body, format_pinned_notes_section, is_trusted_compaction_marker,
    pinned_notes_budget, ArchiveAttach,
};
use crate::{
    archive_segment, clamp_threshold_for_model_and_window, clip, fixed_floor_bytes,
    fixed_floor_tokens, msgs_bytes, msgs_hash, record_compaction_outcome, redact_secrets,
    resolve_model_context_window, resolve_model_key, state_patch_out, sys_text, threshold_for, tok,
    CompactionConfig, CompactionOutcome, FocusCompactReq, HookState, DEFAULT_COMPACT_TOKENS,
    MARKER,
};
use crate::contract::CompactResult;
use crate::contract::TurnState as State;
use impromptu_core::agent::Message;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RoleContextStats {
    pub role: String,
    pub messages: usize,
    pub bytes: usize,
    pub est_tokens: u32,
    pub tool_calls: usize,
    pub tool_results: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ContextBreakdown {
    pub total_est_tokens: u32,
    pub threshold_tokens: u32,
    pub utilization_pct: f64,
    pub system_tokens: u32,
    pub tool_specs_tokens: u32,
    pub tool_specs_count: usize,
    pub messages_count: usize,
    pub tool_results_bytes: usize,
    pub tool_results_tokens: u32,
    pub anchored_tokens_in: Option<u64>,
    pub cooldown_tokens: u32,
    pub compaction_count: usize,
    pub limit_reached: bool,
    pub by_role: BTreeMap<String, RoleContextStats>,
    pub summary_text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ContextParams {
    pub state: Option<Value>,
    #[schemars(with = "Vec<Value>")]
    pub messages: Vec<Message>,
    pub system_prompt: Option<String>,
    pub tool_specs: Vec<Value>,
}

fn msg_bytes(m: &Message) -> usize {
    let calls: usize = m
        .calls
        .iter()
        .map(|c| c.name.len() + c.id.len() + c.args.to_string().len())
        .sum();
    let results: usize = m
        .results
        .iter()
        .map(|r| r.name.len() + r.output.as_ref().map_or_else(String::len, String::len))
        .sum();
    let parts: usize = m.parts.iter().map(|p| serde_json::to_string(p).map_or(0, |s| s.len())).sum();
    m.role.len()
        + m.content.len()
        + m.thought.len()
        + calls
        + results
        + parts
}

fn tool_result_bytes(m: &Message) -> usize {
    m.results
        .iter()
        .map(|r| r.name.len() + r.output.as_ref().map_or_else(String::len, String::len))
        .sum()
}

/// Computes an explainable context utilization breakdown reusing the live compaction estimator
/// (`sys_text`, `msgs_bytes`, `threshold_for`, role thresholds, and `HookState` anchoring/caps).
pub fn context_breakdown(cfg: &CompactionConfig, st: &State) -> Result<ContextBreakdown, String> {
    context_breakdown_for_role(cfg, st, None)
}

pub(crate) fn context_breakdown_for_role(
    cfg: &CompactionConfig,
    st: &State,
    trusted_role: Option<&str>,
) -> Result<ContextBreakdown, String> {
    let eff = cfg.effective_for_state_with_role(st, trusted_role)?;
    let sys_n = st.messages.iter().take_while(|m| m.role == "system").count();
    let sys = sys_text(&st.messages[..sys_n], &st.system_prompt);
    let hook = HookState::from_state(st);
    let mb = msgs_bytes(&st.messages[sys_n..]);
    let unanchored = tok(sys.len() + mb);
    let (total_est_tokens, anchored_tokens_in) = match hook.anchor {
        Some((ti, am, _)) if mb >= am => {
            let ti_u32 = ti.min(u32::MAX as u64) as u32;
            (ti_u32.saturating_add(tok(mb - am)), Some(ti))
        }
        _ => (unanchored, None),
    };
    let tool_specs_bytes: usize =
        st.tool_specs.iter().map(|t| serde_json::to_string(t).map_or(0, |s| s.len())).sum();
    let model_key = resolve_model_key(&eff, &Value::Null, None, &hook);
    let floor_tok = fixed_floor_tokens(&sys, &st.tool_specs);
    let context_window = resolve_model_context_window(st, &Value::Null, &model_key);
    let threshold_tokens = clamp_threshold_for_model_and_window(
        threshold_for(&eff, &sys, &st.tool_specs),
        floor_tok,
        &hook,
        &model_key,
        context_window,
    );
    let utilization_pct = if threshold_tokens == 0 {
        0.0
    } else {
        (f64::from(total_est_tokens) / f64::from(threshold_tokens)) * 100.0
    };

    let mut by_role: BTreeMap<String, RoleContextStats> = BTreeMap::new();
    let mut tool_results_bytes = 0usize;
    for m in st.messages.iter() {
        let b = msg_bytes(m);
        let tr = tool_result_bytes(m);
        tool_results_bytes += tr;
        let entry = by_role
            .entry(m.role.clone())
            .or_insert_with(|| RoleContextStats { role: m.role.clone(), ..Default::default() });
        entry.messages += 1;
        entry.bytes += b;
        entry.est_tokens = tok(entry.bytes);
        entry.tool_calls += m.calls.len();
        entry.tool_results += m.results.len();
    }

    let system_tokens = tok(sys.len());
    let tool_specs_tokens = tok(tool_specs_bytes);
    let tool_results_tokens = tok(tool_results_bytes);
    let default_thresh = eff.threshold_tokens.unwrap_or(DEFAULT_COMPACT_TOKENS);
    let mut summary_text = String::new();
    let _ = writeln!(
        summary_text,
        "Context: ~{total_est_tokens} / {threshold_tokens} est tokens ({utilization_pct:.1}%, base={default_thresh})"
    );
    let _ = writeln!(
        summary_text,
        "  system: ~{system_tokens} tok | tool_specs ({}): ~{tool_specs_tokens} tok | tool_results: ~{tool_results_tokens} tok",
        st.tool_specs.len()
    );
    let _ = writeln!(
        summary_text,
        "  messages: {} | compactions: {} | limit_reached: {}",
        st.messages.len(),
        hook.compaction_count,
        hook.limit_reached
    );
    if !by_role.is_empty() {
        let roles: Vec<String> = by_role
            .values()
            .map(|r| format!("{}: {} msgs (~{} tok)", r.role, r.messages, r.est_tokens))
            .collect();
        let _ = writeln!(summary_text, "  by_role: {}", roles.join(", "));
    }

    Ok(ContextBreakdown {
        total_est_tokens,
        threshold_tokens,
        utilization_pct,
        system_tokens,
        tool_specs_tokens,
        tool_specs_count: st.tool_specs.len(),
        messages_count: st.messages.len(),
        tool_results_bytes,
        tool_results_tokens,
        anchored_tokens_in,
        cooldown_tokens: hook.cooldown,
        compaction_count: hook.compaction_count,
        limit_reached: hook.limit_reached,
        by_role,
        summary_text: summary_text.trim_end().to_string(),
    })
}

pub(crate) fn focus_keywords(focus: &str) -> Vec<String> {
    focus
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-' && c != '/' && c != '.')
        .map(str::trim)
        .filter(|w| w.len() >= 2)
        .map(str::to_ascii_lowercase)
        .collect()
}

pub(crate) fn collect_focus_highlights(dropped: &[Message], focus: &str) -> Vec<String> {
    let kws = focus_keywords(focus);
    if kws.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for m in dropped {
        let content = m.content.trim();
        if !content.is_empty() && !content.contains(MARKER) {
            let low = content.to_ascii_lowercase();
            if kws.iter().any(|k| low.contains(k)) {
                hits.push(format!(
                    "- [{}] {}",
                    m.role,
                    clip(&content.split_whitespace().collect::<Vec<_>>().join(" "), 320)
                ));
            }
        }
        for r in &m.results {
            let raw = match &r.output {
                Ok(s) => s.as_str(),
                Err(e) => e.as_str(),
            };
            let low = raw.to_ascii_lowercase();
            if kws.iter().any(|k| low.contains(k)) {
                hits.push(format!(
                    "- [tool:{}] {}",
                    r.name,
                    clip(&raw.split_whitespace().collect::<Vec<_>>().join(" "), 320)
                ));
            }
        }
    }
    hits.into_iter().rev().take(6).rev().collect()
}

pub(crate) fn skeleton_summary_with_focus(
    dropped: &[Message],
    cfg: &CompactionConfig,
    focus: Option<&str>,
) -> String {
    skeleton_summary_with_focus_and_prefix(&[], dropped, cfg, focus)
}

fn carry_forward_marker_summary(
    body: &str,
    dirs: &mut Vec<String>,
    prior_files: &mut BTreeSet<String>,
    prior_cmds: &mut BTreeSet<String>,
) {
    let Some(start) = body.find("<checkpoint_summary>") else {
        return;
    };
    let inner = &body[start + "<checkpoint_summary>".len()..];
    let inner = inner.rfind("</checkpoint_summary>").map_or(inner, |end| &inner[..end]);
    let mut section: Option<&str> = None;
    for raw in inner.lines() {
        let line = raw.trim();
        if let Some(heading) = line.strip_prefix("### ") {
            section = Some(heading.trim());
            continue;
        }
        if !line.starts_with("- ") {
            continue;
        }
        match section {
            Some("User Directives") => {
                let item = clip(line, 902).to_string();
                if !dirs.contains(&item) {
                    dirs.push(item);
                }
            }
            Some("Files Modified & Read") => {
                prior_files.insert(clip(line, 512).to_string());
            }
            Some("Key Commands") => {
                prior_cmds.insert(clip(line, 130).to_string());
            }
            _ => {}
        }
    }
}

pub(crate) fn skeleton_summary_with_focus_and_prefix(
    retained_prefix: &[Message],
    dropped: &[Message],
    cfg: &CompactionConfig,
    focus: Option<&str>,
) -> String {
    let clean_focus = focus.map(str::trim).filter(|s| !s.is_empty());
    let focus_header = clean_focus
        .map(|f| format!("### Compaction Focus\n- {}\n", clip(&redact_secrets(f), 400)))
        .unwrap_or_default();
    let pinned_notes = collect_pinned_notes(&[retained_prefix, dropped]);
    let pinned_section =
        format_pinned_notes_section(&pinned_notes, pinned_notes_budget(focus_header.len()));
    let (mut dirs, mut tdirs, mut files, mut cmds, mut calls, mut errs) =
        (Vec::new(), Vec::new(), BTreeSet::new(), BTreeSet::new(), 0, 0);
    let (mut prior_files, mut prior_cmds) = (BTreeSet::new(), BTreeSet::new());
    for m in dropped {
        if is_trusted_compaction_marker(m) {
            if let Some(body) = extract_trusted_marker_body(&m.content) {
                carry_forward_marker_summary(body, &mut dirs, &mut prior_files, &mut prior_cmds);
            }
            continue;
        }
        let t = m.content.trim();
        if m.role == "user"
            && m.results.is_empty()
            && !t.is_empty()
            && !t.contains(MARKER)
            && !t.starts_with("now: ")
        {
            dirs.push(format!("- {}", clip(t, 900)));
        }
        for r in &m.results {
            let Ok(raw) = &r.output else {
                errs += 1;
                continue;
            };
            if !cfg.directive_tools.iter().any(|d| d == &r.name) {
                continue;
            }
            let b = if raw.starts_with("[elided ") {
                raw.split_once("preview:\n").map_or("", |(_, p)| p)
            } else {
                raw
            };
            let b = b.strip_suffix("\n...]").unwrap_or(b).trim();
            if b.len() < 120 {
                let compact = b.replace(' ', "");
                if cfg.directive_skip_substrings.iter().any(|s| compact.contains(s)) {
                    continue;
                }
            }
            let c: String = b.split_whitespace().collect::<Vec<_>>().join(" ");
            if !c.is_empty() {
                tdirs.push(format!("- [{}] {}", r.name, clip(&c, 800)));
            }
        }
        for c in &m.calls {
            calls += 1;
            let arg = |k| c.args.get(k).and_then(Value::as_str);
            if let Some(fp) = arg("file_path").or_else(|| arg("path")) {
                files.insert(format!("- [{}] {fp}", &c.name[..c.name.len().min(4)]));
            } else if let Some(cmd) = arg("command").map(str::trim) {
                cmds.insert(format!("- `{}`", clip(cmd, 120)));
            }
        }
    }
    let mut out = String::from("<checkpoint_summary>\n");
    out += &focus_header;
    if !pinned_section.is_empty() {
        out += &pinned_section;
    }
    if let Some(f) = clean_focus {
        let hits = collect_focus_highlights(dropped, f);
        if !hits.is_empty() {
            out += &format!("### Focus Highlights\n{}\n", hits.join("\n"));
        }
    }
    let ad: Vec<_> =
        dirs.into_iter().rev().take(4).rev().chain(tdirs.into_iter().rev().take(3).rev()).collect();
    // Prefer newly folded files/commands so older carried-forward entries cannot crowd them out.
    prior_files.retain(|f| !files.contains(f));
    prior_cmds.retain(|c| !cmds.contains(c));
    let merged_files: Vec<_> = files.into_iter().chain(prior_files).take(24).collect();
    let merged_cmds: Vec<_> = cmds.into_iter().chain(prior_cmds).take(12).collect();
    for (h, v) in [
        ("User Directives", ad),
        ("Files Modified & Read", merged_files),
        ("Key Commands", merged_cmds),
    ] {
        if !v.is_empty() {
            out += &format!("### {h}\n{}\n", v.join("\n"));
        }
    }
    out += &format!(
        "### Tool Summary\n- Dropped turns: {}, tool_calls: {calls}, tool_errors: {errs}\n</checkpoint_summary>",
        dropped.len()
    );
    bound_checkpoint_summary(out)
}

/// Runs manual `/compact [focus]` compaction with optional target token `budget`, preserving a
/// secret-redacted `### Compaction Focus` section & focus-matched highlights in `<checkpoint_summary>`,
/// resetting `HookState` anchoring/cooldown, and updating `compaction_count` / `RotationSignal`.
pub fn compact_with_focus(
    cfg: &CompactionConfig,
    st: &State,
    focus: Option<&str>,
    budget: Option<usize>,
) -> Result<CompactResult, String> {
    compact_with_focus_for_role(cfg, st, focus, budget, None)
}

pub(crate) fn compact_with_focus_for_role(
    cfg: &CompactionConfig,
    st: &State,
    focus: Option<&str>,
    budget: Option<usize>,
    trusted_role: Option<&str>,
) -> Result<CompactResult, String> {
    let eff = cfg.effective_for_state_with_role(st, trusted_role)?;
    let focus = focus.map(str::trim).filter(|s| !s.is_empty());
    let clean_focus = focus.map(redact_secrets);
    let sys_n = st.messages.iter().take_while(|m| m.role == "system").count();
    let ns = &st.messages[sys_n..];
    if ns.is_empty() {
        return Ok(CompactResult { messages: (*st.messages).clone(), patch: None, retry: false });
    }
    let pre_ns_len = ns.len();
    let sys = sys_text(&st.messages[..sys_n], &st.system_prompt);
    let floor_bytes = fixed_floor_bytes(&sys, &st.tool_specs);
    let mb = msgs_bytes(ns);
    let eff_tok = tok(floor_bytes + mb);
    let target_thresh = budget
        .map(|b| (b.min(u32::MAX as usize) as u32).max(1))
        .unwrap_or_else(|| (eff_tok / 2).max(1));

    let prev = HookState::from_state(st);
    let valid_prefix = (prev.compaction_count > 0)
        .then_some(prev.prefix_anchor)
        .flatten()
        .filter(|&(l, h)| l <= ns.len() && msgs_hash(&sys, &ns[..l]) == h)
        .map_or(0, |(l, _)| l);
    let (mut replaced_ns, dropped, mut freed, mut est_after, used_pinned) =
        crate::compact_slice_with_focus_and_pinned(FocusCompactReq {
            sys_len: floor_bytes,
            msgs: ns,
            eff_tok,
            thresh: target_thresh,
            emerg: true,
            cfg: &eff,
            focus: clean_focus.as_deref(),
            pinned_prefix: valid_prefix,
        });
    let after_ns_len = replaced_ns.len();
    let mut full = st.messages[..sys_n].to_vec();
    full.append(&mut replaced_ns);
    if freed == 0 && dropped.is_empty() {
        return Ok(CompactResult { messages: (*st.messages).clone(), patch: None, retry: false });
    }

    let mut hook = prev.clone();
    let model_key = resolve_model_key(&eff, &Value::Null, None, &hook);
    let floor_tok = tok(floor_bytes);
    hook.anchor = None;
    hook.prefix_anchor = (used_pinned > 0 && used_pinned <= full.len().saturating_sub(sys_n))
        .then(|| (used_pinned, msgs_hash(&sys, &full[sys_n..sys_n + used_pinned])));
    hook.cooldown = 0;
    hook.awaiting_reply = false;
    let context_window = resolve_model_context_window(st, &Value::Null, &model_key);
    hook.last_thresh = clamp_threshold_for_model_and_window(
        threshold_for(&eff, &sys, &st.tool_specs),
        floor_tok,
        &hook,
        &model_key,
        context_window,
    );
    let reason = if clean_focus.is_some() { "manual_focus" } else { "manual" };
    if eff.write_segments && !dropped.is_empty() {
        if let Some(seg) =
            archive_segment(&eff, sys.len(), &dropped, full.len(), true, eff.spawn_depth)
        {
            let added_tok = tok(attach_archive_pointer(
                &mut full[sys_n..],
                &ArchiveAttach {
                    before: ns,
                    used_pinned,
                    had_dropped: true,
                    segment: &seg,
                    max_added_tokens: None,
                },
            ));
            est_after = est_after.saturating_add(added_tok);
            freed = freed.saturating_sub(added_tok);
        }
    }
    let rep_freed = eff_tok.saturating_sub(est_after).max(freed);
    let (done, rotation) = record_compaction_outcome(
        &mut hook,
        &eff,
        CompactionOutcome {
            reason,
            freed_tokens: rep_freed,
            est_tokens_after: est_after,
            messages_before: pre_ns_len,
            messages_after: after_ns_len,
            model: Some(model_key),
        },
    );
    let patch = state_patch_out(st, &prev, &hook, Some(full.clone()), done, rotation);
    Ok(CompactResult { messages: full, patch, retry: false })
}
