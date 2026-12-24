//! Pure deterministic 7-kind comment anchor validation, re-anchoring (`exact`, `shifted`,
//! `modified`, `outdated`, `detached`), and capability-aware outbound anchor degradation
//! (`specs/diff-mode.md` §7.2).

use crate::refs::{sha256_hex, validate_rel_path, validate_rev_spec};
use crate::types::{
    AnchorSpan, AnchorTarget, ChangeSnapshot, ChangeTour, CommentAnchor, DiffHunk, DiffLineKind,
    DiffSide, FileDiff, FileDiffMeta, FileStatus, OutboundAnchor, ReanchorStatus, ResolvedAnchor,
    ResolvedSpan, ReviewProviderCaps, MAX_ANCHOR_CONTEXT_LINES, MAX_MULTI_HUNK_SPANS,
    MAX_QUOTE_BYTES, MAX_QUOTE_LINES, MIN_MULTI_HUNK_SPANS,
};
use std::collections::{BTreeMap, BTreeSet};

/// Validates and normalizes an immutable [`CommentAnchor`] (enforcing relative paths, valid line
/// ranges, `2..=16` `multi_hunk` spans, `<= 40` lines / `<= 4 KiB` quote cap, `quote_sha256`
/// consistency, and `<= 3` context lines).
pub fn validate_and_normalize_anchor(mut anchor: CommentAnchor) -> Result<CommentAnchor, String> {
    validate_rev_spec("anchor.rev_id", &anchor.rev_id)?;
    validate_rev_spec("anchor.snapshot_hash", &anchor.snapshot_hash)?;
    if let Some(ref base) = anchor.base_rev {
        validate_rev_spec("anchor.base_rev", base)?;
    }
    if anchor.context_before.len() > MAX_ANCHOR_CONTEXT_LINES {
        anchor.context_before.truncate(MAX_ANCHOR_CONTEXT_LINES);
    }
    if anchor.context_after.len() > MAX_ANCHOR_CONTEXT_LINES {
        anchor.context_after.truncate(MAX_ANCHOR_CONTEXT_LINES);
    }
    if let Some(ref q) = anchor.quote {
        validate_quote("anchor.quote", q)?;
        let computed = sha256_hex(q.as_bytes());
        if let Some(ref declared) = anchor.quote_sha256 {
            if declared != &computed {
                return Err(format!(
                    "anchor.quote_sha256 mismatch: expected {computed}, got {declared}"
                ));
            }
        } else {
            anchor.quote_sha256 = Some(computed);
        }
    }

    anchor.target = match anchor.target {
        AnchorTarget::Line { path, side, line, hunk_id } => {
            let p = validate_rel_path(&path)?;
            if line == 0 {
                return Err("line anchor requires line >= 1".into());
            }
            AnchorTarget::Line { path: p, side, line, hunk_id }
        }
        AnchorTarget::Range { path, side, start_line, end_line, hunk_id } => {
            let p = validate_rel_path(&path)?;
            if start_line == 0 || end_line < start_line {
                return Err(format!("invalid range anchor {start_line}..={end_line}"));
            }
            AnchorTarget::Range { path: p, side, start_line, end_line, hunk_id }
        }
        AnchorTarget::Hunk { path, hunk_id } => {
            let p = validate_rel_path(&path)?;
            if !hunk_id.starts_with("h:") || hunk_id.len() < 4 {
                return Err(format!("invalid hunk anchor id '{hunk_id}'"));
            }
            AnchorTarget::Hunk { path: p, hunk_id }
        }
        AnchorTarget::MultiHunk { spans } => {
            if !(MIN_MULTI_HUNK_SPANS..=MAX_MULTI_HUNK_SPANS).contains(&spans.len()) {
                return Err(format!(
                    "multi_hunk anchor requires {MIN_MULTI_HUNK_SPANS}..={MAX_MULTI_HUNK_SPANS} spans, got {}",
                    spans.len()
                ));
            }
            let mut clean = Vec::with_capacity(spans.len());
            for mut sp in spans {
                sp.path = validate_rel_path(&sp.path)?;
                if sp.start_line == 0 || sp.end_line < sp.start_line {
                    return Err(format!(
                        "invalid multi_hunk span {}..={}",
                        sp.start_line, sp.end_line
                    ));
                }
                if let Some(ref q) = sp.quote {
                    validate_quote("multi_hunk.quote", q)?;
                    let computed = sha256_hex(q.as_bytes());
                    if let Some(ref declared) = sp.quote_sha256 {
                        if declared != &computed {
                            return Err("multi_hunk span quote_sha256 mismatch".into());
                        }
                    } else {
                        sp.quote_sha256 = Some(computed);
                    }
                }
                clean.push(sp);
            }
            AnchorTarget::MultiHunk { spans: clean }
        }
        AnchorTarget::File { path, old_path } => {
            let p = validate_rel_path(&path)?;
            let op = old_path.as_deref().map(validate_rel_path).transpose()?;
            AnchorTarget::File { path: p, old_path: op }
        }
        AnchorTarget::Slice { slice_id, tour_id, slice_title, member_hunk_ids } => {
            if slice_id.trim().is_empty()
                || tour_id.trim().is_empty()
                || slice_title.trim().is_empty()
            {
                return Err("slice anchor requires non-empty slice_id, tour_id, and slice_title".into());
            }
            AnchorTarget::Slice { slice_id, tour_id, slice_title, member_hunk_ids }
        }
        AnchorTarget::Change => AnchorTarget::Change,
    };
    Ok(anchor)
}

fn validate_quote(label: &str, q: &str) -> Result<(), String> {
    if q.len() > MAX_QUOTE_BYTES {
        return Err(format!("{label} exceeds {MAX_QUOTE_BYTES} bytes"));
    }
    if q.lines().count() > MAX_QUOTE_LINES {
        return Err(format!("{label} exceeds {MAX_QUOTE_LINES} lines"));
    }
    if q.contains('\0') {
        return Err(format!("{label} must not contain NUL bytes"));
    }
    Ok(())
}

/// Extracts distinct anchored file paths (used for task `file_scopes` and `smart` grouping).
pub fn anchor_paths(anchor: &CommentAnchor) -> Vec<String> {
    let mut set = BTreeSet::new();
    match &anchor.target {
        AnchorTarget::Line { path, .. }
        | AnchorTarget::Range { path, .. }
        | AnchorTarget::Hunk { path, .. }
        | AnchorTarget::File { path, .. } => {
            set.insert(path.clone());
        }
        AnchorTarget::MultiHunk { spans } => {
            for sp in spans {
                set.insert(sp.path.clone());
            }
        }
        AnchorTarget::Slice { .. } | AnchorTarget::Change => {}
    }
    set.into_iter().collect()
}

/// Pure deterministic re-anchoring across all 7 [`CommentAnchor`] kinds (`specs/diff-mode.md`
/// §7.2). Never mutates `anchor`.
///
/// - `exact`: identical `snapshot_hash`, or same/renamed path + identical span + matching quote.
/// - `shifted`: moved cleanly via delta or **unique** exact quote (+ context) match.
/// - `modified`: replacement lines exist at/overlapping the span with changed content.
/// - `outdated`: file/lines deleted or multiple ambiguous quote matches (never guessed).
/// - `detached`: `slice` anchor whose slice no longer exists and `< 50%` of `member_hunk_ids`
///   survive in any target tour slice (preserves `surviving_hunk_ids`).
pub fn reanchor_comment(
    anchor: &CommentAnchor,
    target: &ChangeSnapshot,
    file_diffs: &BTreeMap<String, FileDiff>,
    target_tour: Option<&ChangeTour>,
) -> ResolvedAnchor {
    let target_hash = target.rev.snapshot_hash.clone();
    let orig_rev = anchor.rev_id.clone();
    let same_snapshot = anchor.snapshot_hash == target_hash;
    // External review providers that sync independently of snapshot resolution emit
    // `snapshot_hash = "rev:<rev_id>"`; treat a matching non-interdiff revision as exact
    // once the target file is verified present (when its `FileDiff` is not cached locally).
    let same_rev_tag = target.interdiff.is_none()
        && !target.rev.rev_id.is_empty()
        && anchor.rev_id == target.rev.rev_id
        && anchor.snapshot_hash.strip_prefix("rev:") == Some(target.rev.rev_id.as_str());

    match &anchor.target {
        AnchorTarget::Change => ResolvedAnchor {
            status: ReanchorStatus::Exact,
            target_snapshot_hash: target_hash,
            original_rev_id: orig_rev,
            path: None,
            side: None,
            start_line: None,
            end_line: None,
            hunk_id: None,
            slice_id: None,
            spans: Vec::new(),
            surviving_hunk_ids: Vec::new(),
            renamed: false,
            reason: None,
        },

        AnchorTarget::File { path, old_path } => {
            if same_snapshot {
                return ResolvedAnchor {
                    status: ReanchorStatus::Exact,
                    target_snapshot_hash: target_hash,
                    original_rev_id: orig_rev,
                    path: Some(path.clone()),
                    side: None,
                    start_line: None,
                    end_line: None,
                    hunk_id: None,
                    slice_id: anchor.slice_id.clone(),
                    spans: Vec::new(),
                    surviving_hunk_ids: Vec::new(),
                    renamed: false,
                    reason: None,
                };
            }
            match resolve_file_meta(target, path, old_path.as_deref()) {
                Some((fm, renamed)) if fm.status != FileStatus::Deleted => ResolvedAnchor {
                    status: ReanchorStatus::Exact,
                    target_snapshot_hash: target_hash,
                    original_rev_id: orig_rev,
                    path: Some(fm.path.clone()),
                    side: None,
                    start_line: None,
                    end_line: None,
                    hunk_id: None,
                    slice_id: anchor.slice_id.clone(),
                    spans: Vec::new(),
                    surviving_hunk_ids: Vec::new(),
                    renamed,
                    reason: renamed.then(|| format!("renamed_from:{path}")),
                },
                Some((fm, renamed)) => ResolvedAnchor {
                    status: ReanchorStatus::Outdated,
                    target_snapshot_hash: target_hash,
                    original_rev_id: orig_rev,
                    path: Some(fm.path.clone()),
                    side: None,
                    start_line: None,
                    end_line: None,
                    hunk_id: None,
                    slice_id: None,
                    spans: Vec::new(),
                    surviving_hunk_ids: Vec::new(),
                    renamed,
                    reason: Some("file_deleted".into()),
                },
                None => ResolvedAnchor {
                    status: ReanchorStatus::Outdated,
                    target_snapshot_hash: target_hash,
                    original_rev_id: orig_rev,
                    path: Some(path.clone()),
                    side: None,
                    start_line: None,
                    end_line: None,
                    hunk_id: None,
                    slice_id: None,
                    spans: Vec::new(),
                    surviving_hunk_ids: Vec::new(),
                    renamed: false,
                    reason: Some("file_missing".into()),
                },
            }
        }

        AnchorTarget::Line { path, side, line, hunk_id } => reanchor_line_or_range(
            LineRangeQuery {
                path,
                side: *side,
                start_line: *line,
                end_line: *line,
                hunk_id: hunk_id.as_deref(),
                quote: anchor.quote.as_deref(),
                quote_sha256: anchor.quote_sha256.as_deref(),
                context_before: &anchor.context_before,
                context_after: &anchor.context_after,
                slice_id: anchor.slice_id.as_deref(),
                original_rev_id: &orig_rev,
                same_snapshot,
                same_rev_tag: same_rev_tag
                    && (*side == DiffSide::New || anchor.base_rev == target.rev.base_rev),
            },
            target,
            file_diffs,
        ),

        AnchorTarget::Range { path, side, start_line, end_line, hunk_id } => {
            reanchor_line_or_range(
                LineRangeQuery {
                    path,
                    side: *side,
                    start_line: *start_line,
                    end_line: *end_line,
                    hunk_id: hunk_id.as_deref(),
                    quote: anchor.quote.as_deref(),
                    quote_sha256: anchor.quote_sha256.as_deref(),
                    context_before: &anchor.context_before,
                    context_after: &anchor.context_after,
                    slice_id: anchor.slice_id.as_deref(),
                    original_rev_id: &orig_rev,
                    same_snapshot,
                    same_rev_tag: same_rev_tag
                        && (*side == DiffSide::New || anchor.base_rev == target.rev.base_rev),
                },
                target,
                file_diffs,
            )
        }

        AnchorTarget::Hunk { path, hunk_id } => {
            reanchor_hunk(anchor, path, hunk_id, same_snapshot, target, file_diffs)
        }

        AnchorTarget::MultiHunk { spans } => {
            reanchor_multi_hunk(anchor, spans, same_snapshot, target, file_diffs)
        }

        AnchorTarget::Slice { slice_id, tour_id, member_hunk_ids, .. } => reanchor_slice(
            slice_id,
            tour_id,
            member_hunk_ids,
            &orig_rev,
            same_snapshot,
            target,
            target_tour,
        ),
    }
}

struct LineRangeQuery<'a> {
    path: &'a str,
    side: DiffSide,
    start_line: u32,
    end_line: u32,
    hunk_id: Option<&'a str>,
    quote: Option<&'a str>,
    quote_sha256: Option<&'a str>,
    context_before: &'a [String],
    context_after: &'a [String],
    slice_id: Option<&'a str>,
    original_rev_id: &'a str,
    same_snapshot: bool,
    same_rev_tag: bool,
}

fn reanchor_line_or_range(
    q: LineRangeQuery<'_>,
    target: &ChangeSnapshot,
    file_diffs: &BTreeMap<String, FileDiff>,
) -> ResolvedAnchor {
    let target_hash = target.rev.snapshot_hash.clone();
    if q.same_snapshot {
        return ResolvedAnchor {
            status: ReanchorStatus::Exact,
            target_snapshot_hash: target_hash,
            original_rev_id: q.original_rev_id.to_string(),
            path: Some(q.path.to_string()),
            side: Some(q.side),
            start_line: Some(q.start_line),
            end_line: Some(q.end_line),
            hunk_id: q.hunk_id.map(str::to_string),
            slice_id: q.slice_id.map(str::to_string),
            spans: Vec::new(),
            surviving_hunk_ids: Vec::new(),
            renamed: false,
            reason: None,
        };
    }

    let Some((fm, renamed)) = resolve_file_meta(target, q.path, None) else {
        return outdated_at_path(target_hash, q.original_rev_id, q.path, false, "file_missing");
    };
    if fm.status == FileStatus::Deleted {
        return outdated_at_path(target_hash, q.original_rev_id, &fm.path, renamed, "file_deleted");
    }
    let Some(fd) = file_diffs.get(&fm.path) else {
        if q.same_rev_tag && !renamed {
            return ResolvedAnchor {
                status: ReanchorStatus::Exact,
                target_snapshot_hash: target_hash,
                original_rev_id: q.original_rev_id.to_string(),
                path: Some(fm.path.clone()),
                side: Some(q.side),
                start_line: Some(q.start_line),
                end_line: Some(q.end_line),
                hunk_id: q.hunk_id.map(str::to_string),
                slice_id: q.slice_id.map(str::to_string),
                spans: Vec::new(),
                surviving_hunk_ids: Vec::new(),
                renamed: false,
                reason: None,
            };
        }
        return outdated_at_path(
            target_hash,
            q.original_rev_id,
            &fm.path,
            renamed,
            "file_diff_unavailable",
        );
    };

    let side_lines = collect_side_lines(&fd.hunks, q.side);
    let want_sha = q.quote_sha256.map(str::to_string).or_else(|| q.quote.map(|s| sha256_hex(s.as_bytes())));
    let span_len = (q.end_line.saturating_sub(q.start_line) + 1) as usize;

    // 1. Exact: identical line numbers and matching `quote_sha256` (follows `old_path -> path`).
    if let Some((exact_text, exact_hid)) = extract_exact_span(&side_lines, q.start_line, q.end_line)
    {
        let matches_quote = match (&want_sha, q.quote) {
            (Some(sha), _) => sha256_hex(exact_text.as_bytes()) == *sha,
            (None, None) => q.hunk_id.is_some_and(|hid| hid == exact_hid),
            _ => false,
        };
        if matches_quote {
            return ResolvedAnchor {
                status: ReanchorStatus::Exact,
                target_snapshot_hash: target_hash,
                original_rev_id: q.original_rev_id.to_string(),
                path: Some(fm.path.clone()),
                side: Some(q.side),
                start_line: Some(q.start_line),
                end_line: Some(q.end_line),
                hunk_id: Some(exact_hid),
                slice_id: q.slice_id.map(str::to_string),
                spans: Vec::new(),
                surviving_hunk_ids: Vec::new(),
                renamed,
                reason: None,
            };
        }
    }

    // 2. Shifted: search all contiguous windows of length `span_len` for exact quote match;
    //    disambiguate with `context_before`/`context_after`, refusing ambiguous multi-matches.
    if let Some(ref sha) = want_sha {
        let mut quote_hits: Vec<(u32, u32, String, usize)> = Vec::new();
        if span_len > 0 && side_lines.len() >= span_len {
            for win_start in 0..=(side_lines.len() - span_len) {
                let win = &side_lines[win_start..win_start + span_len];
                if !is_contiguous(win) {
                    continue;
                }
                let joined = join_window(win);
                if &sha256_hex(joined.as_bytes()) == sha {
                    let ctx_score = score_context(
                        &side_lines,
                        win_start,
                        win_start + span_len,
                        q.context_before,
                        q.context_after,
                    );
                    quote_hits.push((
                        win[0].line,
                        win[span_len - 1].line,
                        win[0].hunk_id.clone(),
                        ctx_score,
                    ));
                }
            }
        }
        if quote_hits.len() == 1 {
            let (s, e, hid, _) = quote_hits.remove(0);
            return ResolvedAnchor {
                status: ReanchorStatus::Shifted,
                target_snapshot_hash: target_hash,
                original_rev_id: q.original_rev_id.to_string(),
                path: Some(fm.path.clone()),
                side: Some(q.side),
                start_line: Some(s),
                end_line: Some(e),
                hunk_id: Some(hid),
                slice_id: q.slice_id.map(str::to_string),
                spans: Vec::new(),
                surviving_hunk_ids: Vec::new(),
                renamed,
                reason: Some("unique_quote_match".into()),
            };
        }
        if quote_hits.len() > 1 {
            let need_ctx = !q.context_before.is_empty() || !q.context_after.is_empty();
            if need_ctx {
                let best = quote_hits.iter().map(|h| h.3).max().unwrap_or(0);
                let best_hits: Vec<_> =
                    quote_hits.into_iter().filter(|h| h.3 == best && best > 0).collect();
                if best_hits.len() == 1 {
                    let (s, e, hid, _) = &best_hits[0];
                    return ResolvedAnchor {
                        status: ReanchorStatus::Shifted,
                        target_snapshot_hash: target_hash,
                        original_rev_id: q.original_rev_id.to_string(),
                        path: Some(fm.path.clone()),
                        side: Some(q.side),
                        start_line: Some(*s),
                        end_line: Some(*e),
                        hunk_id: Some(hid.clone()),
                        slice_id: q.slice_id.map(str::to_string),
                        spans: Vec::new(),
                        surviving_hunk_ids: Vec::new(),
                        renamed,
                        reason: Some("unique_context_match".into()),
                    };
                }
            }
            // Multiple ambiguous matches -> fail-closed `Outdated` (never guess).
            return outdated_at_path(
                target_hash,
                q.original_rev_id,
                &fm.path,
                renamed,
                "ambiguous_quote_match",
            );
        }
    }

    // 3. Modified: lines exist overlapping `start_line..=end_line` with edited (replacement) lines,
    //    AND it wasn't purely deleted.
    if let Some((rep_s, rep_e, rep_hid)) =
        find_modified_overlap(&fd.hunks, q.side, q.start_line, q.end_line)
    {
        return ResolvedAnchor {
            status: ReanchorStatus::Modified,
            target_snapshot_hash: target_hash,
            original_rev_id: q.original_rev_id.to_string(),
            path: Some(fm.path.clone()),
            side: Some(q.side),
            start_line: Some(rep_s),
            end_line: Some(rep_e),
            hunk_id: Some(rep_hid),
            slice_id: q.slice_id.map(str::to_string),
            spans: Vec::new(),
            surviving_hunk_ids: Vec::new(),
            renamed,
            reason: Some("span_modified".into()),
        };
    }

    // 4. Outdated: deleted or absent from target snapshot.
    outdated_at_path(target_hash, q.original_rev_id, &fm.path, renamed, "lines_deleted_or_missing")
}

fn reanchor_hunk(
    anchor: &CommentAnchor,
    path: &str,
    hunk_id: &str,
    same_snapshot: bool,
    target: &ChangeSnapshot,
    file_diffs: &BTreeMap<String, FileDiff>,
) -> ResolvedAnchor {
    let target_hash = target.rev.snapshot_hash.clone();
    let orig_rev = anchor.rev_id.clone();
    if same_snapshot {
        return ResolvedAnchor {
            status: ReanchorStatus::Exact,
            target_snapshot_hash: target_hash,
            original_rev_id: orig_rev,
            path: Some(path.to_string()),
            side: None,
            start_line: None,
            end_line: None,
            hunk_id: Some(hunk_id.to_string()),
            slice_id: anchor.slice_id.clone(),
            spans: Vec::new(),
            surviving_hunk_ids: Vec::new(),
            renamed: false,
            reason: None,
        };
    }
    let Some((fm, renamed)) = resolve_file_meta(target, path, None) else {
        return outdated_at_path(target_hash, &orig_rev, path, false, "file_missing");
    };
    if fm.status == FileStatus::Deleted {
        return outdated_at_path(target_hash, &orig_rev, &fm.path, renamed, "file_deleted");
    }
    if fm.hunk_ids.iter().any(|h| h == hunk_id) {
        let (start_line, end_line) = file_diffs
            .get(&fm.path)
            .and_then(|fd| fd.hunks.iter().find(|h| h.hunk_id == hunk_id))
            .map(|h| (Some(h.new_start), Some(h.new_start.saturating_add(h.new_count.saturating_sub(1)))))
            .unwrap_or((None, None));
        return ResolvedAnchor {
            status: ReanchorStatus::Exact,
            target_snapshot_hash: target_hash,
            original_rev_id: orig_rev,
            path: Some(fm.path.clone()),
            side: Some(DiffSide::New),
            start_line,
            end_line,
            hunk_id: Some(hunk_id.to_string()),
            slice_id: anchor.slice_id.clone(),
            spans: Vec::new(),
            surviving_hunk_ids: Vec::new(),
            renamed,
            reason: None,
        };
    }
    if let Some(fd) = file_diffs.get(&fm.path) {
        if let Some(want_sha) = anchor
            .quote_sha256
            .clone()
            .or_else(|| anchor.quote.as_deref().map(|q| sha256_hex(q.as_bytes())))
        {
            let matching: Vec<&DiffHunk> = fd
                .hunks
                .iter()
                .filter(|h| hunk_changed_quote_sha(h) == want_sha || h.content_hash == want_sha)
                .collect();
            if matching.len() == 1 {
                let h = matching[0];
                return ResolvedAnchor {
                    status: ReanchorStatus::Shifted,
                    target_snapshot_hash: target_hash,
                    original_rev_id: orig_rev,
                    path: Some(fm.path.clone()),
                    side: Some(DiffSide::New),
                    start_line: Some(h.new_start),
                    end_line: Some(h.new_start.saturating_add(h.new_count.saturating_sub(1))),
                    hunk_id: Some(h.hunk_id.clone()),
                    slice_id: anchor.slice_id.clone(),
                    spans: Vec::new(),
                    surviving_hunk_ids: Vec::new(),
                    renamed,
                    reason: Some("hunk_shifted".into()),
                };
            }
            if matching.len() > 1 {
                return outdated_at_path(
                    target_hash,
                    &orig_rev,
                    &fm.path,
                    renamed,
                    "ambiguous_hunk_match",
                );
            }
        }
        if let Some(ref sym) = anchor.symbol {
            let by_sym: Vec<&DiffHunk> = fd
                .hunks
                .iter()
                .filter(|h| h.header_symbol.as_deref() == Some(sym.as_str()))
                .collect();
            if by_sym.len() == 1 {
                let h = by_sym[0];
                return ResolvedAnchor {
                    status: ReanchorStatus::Modified,
                    target_snapshot_hash: target_hash,
                    original_rev_id: orig_rev,
                    path: Some(fm.path.clone()),
                    side: Some(DiffSide::New),
                    start_line: Some(h.new_start),
                    end_line: Some(h.new_start.saturating_add(h.new_count.saturating_sub(1))),
                    hunk_id: Some(h.hunk_id.clone()),
                    slice_id: anchor.slice_id.clone(),
                    spans: Vec::new(),
                    surviving_hunk_ids: Vec::new(),
                    renamed,
                    reason: Some("hunk_modified".into()),
                };
            }
        }
    }
    outdated_at_path(target_hash, &orig_rev, &fm.path, renamed, "hunk_outdated")
}

fn reanchor_multi_hunk(
    anchor: &CommentAnchor,
    spans: &[AnchorSpan],
    same_snapshot: bool,
    target: &ChangeSnapshot,
    file_diffs: &BTreeMap<String, FileDiff>,
) -> ResolvedAnchor {
    let mut resolved_spans = Vec::with_capacity(spans.len());
    let mut worst = ReanchorStatus::Exact;
    let mut any_renamed = false;
    for sp in spans {
        let r = reanchor_line_or_range(
            LineRangeQuery {
                path: &sp.path,
                side: sp.side,
                start_line: sp.start_line,
                end_line: sp.end_line,
                hunk_id: sp.hunk_id.as_deref(),
                quote: sp.quote.as_deref(),
                quote_sha256: sp.quote_sha256.as_deref(),
                context_before: &[],
                context_after: &[],
                slice_id: anchor.slice_id.as_deref(),
                original_rev_id: &anchor.rev_id,
                same_snapshot,
                same_rev_tag: false,
            },
            target,
            file_diffs,
        );
        if r.status > worst {
            worst = r.status;
        }
        any_renamed |= r.renamed;
        resolved_spans.push(ResolvedSpan {
            status: r.status,
            path: r.path.unwrap_or_else(|| sp.path.clone()),
            side: r.side,
            start_line: r.start_line,
            end_line: r.end_line,
            hunk_id: r.hunk_id,
        });
    }
    let primary = resolved_spans.first().cloned();
    ResolvedAnchor {
        status: worst,
        target_snapshot_hash: target.rev.snapshot_hash.clone(),
        original_rev_id: anchor.rev_id.clone(),
        path: primary.as_ref().map(|p| p.path.clone()),
        side: primary.as_ref().and_then(|p| p.side),
        start_line: primary.as_ref().and_then(|p| p.start_line),
        end_line: primary.as_ref().and_then(|p| p.end_line),
        hunk_id: primary.as_ref().and_then(|p| p.hunk_id.clone()),
        slice_id: anchor.slice_id.clone(),
        spans: resolved_spans,
        surviving_hunk_ids: Vec::new(),
        renamed: any_renamed,
        reason: (worst != ReanchorStatus::Exact).then(|| format!("worst_span:{}", worst.as_str())),
    }
}

fn reanchor_slice(
    slice_id: &str,
    tour_id: &str,
    member_hunk_ids: &[String],
    orig_rev: &str,
    same_snapshot: bool,
    target: &ChangeSnapshot,
    target_tour: Option<&ChangeTour>,
) -> ResolvedAnchor {
    let target_hash = target.rev.snapshot_hash.clone();
    let live_hunks: BTreeSet<&str> =
        target.files.iter().flat_map(|f| f.hunk_ids.iter().map(String::as_str)).collect();
    let surviving: Vec<String> =
        member_hunk_ids.iter().filter(|h| live_hunks.contains(h.as_str())).cloned().collect();

    if same_snapshot && target_tour.is_none_or(|t| t.tour_id == tour_id) {
        return ResolvedAnchor {
            status: ReanchorStatus::Exact,
            target_snapshot_hash: target_hash,
            original_rev_id: orig_rev.to_string(),
            path: None,
            side: None,
            start_line: None,
            end_line: None,
            hunk_id: None,
            slice_id: Some(slice_id.to_string()),
            spans: Vec::new(),
            surviving_hunk_ids: surviving,
            renamed: false,
            reason: None,
        };
    }

    if let Some(tour) = target_tour {
        if let Some(matched) = tour.slices.iter().find(|s| {
            s.slice_id == slice_id || s.supersedes_slice_id.as_deref() == Some(slice_id)
        }) {
            let status = if tour.tour_id == tour_id && same_snapshot {
                ReanchorStatus::Exact
            } else if !member_hunk_ids.is_empty()
                && member_hunk_ids.iter().all(|h| matched.hunk_refs.contains(h))
                && matched.hunk_refs.len() == member_hunk_ids.len()
            {
                ReanchorStatus::Shifted
            } else {
                ReanchorStatus::Modified
            };
            return ResolvedAnchor {
                status,
                target_snapshot_hash: target_hash,
                original_rev_id: orig_rev.to_string(),
                path: None,
                side: None,
                start_line: None,
                end_line: None,
                hunk_id: None,
                slice_id: Some(matched.slice_id.clone()),
                spans: Vec::new(),
                surviving_hunk_ids: surviving,
                renamed: false,
                reason: None,
            };
        }

        // Fall back to `>= 50%` overlap of `member_hunk_ids` (`specs/diff-mode.md` §7.2 #5).
        if !member_hunk_ids.is_empty() {
            let mut best: Option<(&str, usize)> = None;
            for s in &tour.slices {
                let overlap =
                    member_hunk_ids.iter().filter(|h| s.hunk_refs.contains(h)).count();
                if overlap * 2 >= member_hunk_ids.len()
                    && best.is_none_or(|(_, prev)| overlap > prev)
                {
                    best = Some((s.slice_id.as_str(), overlap));
                }
            }
            if let Some((best_id, _)) = best {
                return ResolvedAnchor {
                    status: ReanchorStatus::Modified,
                    target_snapshot_hash: target_hash,
                    original_rev_id: orig_rev.to_string(),
                    path: None,
                    side: None,
                    start_line: None,
                    end_line: None,
                    hunk_id: None,
                    slice_id: Some(best_id.to_string()),
                    spans: Vec::new(),
                    surviving_hunk_ids: surviving,
                    renamed: false,
                    reason: Some("member_hunk_overlap".into()),
                };
            }
        }
    }

    ResolvedAnchor {
        status: ReanchorStatus::Detached,
        target_snapshot_hash: target_hash,
        original_rev_id: orig_rev.to_string(),
        path: None,
        side: None,
        start_line: None,
        end_line: None,
        hunk_id: None,
        slice_id: None,
        spans: Vec::new(),
        surviving_hunk_ids: surviving,
        renamed: false,
        reason: Some("slice_detached".into()),
    }
}

fn resolve_file_meta<'a>(
    snapshot: &'a ChangeSnapshot,
    path: &str,
    old_path: Option<&str>,
) -> Option<(&'a FileDiffMeta, bool)> {
    if let Some(exact) = snapshot.files.iter().find(|f| f.path == path) {
        return Some((exact, false));
    }
    if let Some(renamed) = snapshot.files.iter().find(|f| {
        matches!(f.status, FileStatus::Renamed | FileStatus::Copied)
            && f.old_path.as_deref() == Some(path)
    }) {
        return Some((renamed, true));
    }
    if let Some(op) = old_path {
        if let Some(by_old) =
            snapshot.files.iter().find(|f| f.path == op || f.old_path.as_deref() == Some(op))
        {
            return Some((by_old, by_old.path != path));
        }
    }
    None
}

fn outdated_at_path(
    target_snapshot_hash: String,
    original_rev_id: &str,
    path: &str,
    renamed: bool,
    reason: &str,
) -> ResolvedAnchor {
    ResolvedAnchor {
        status: ReanchorStatus::Outdated,
        target_snapshot_hash,
        original_rev_id: original_rev_id.to_string(),
        path: Some(path.to_string()),
        side: None,
        start_line: None,
        end_line: None,
        hunk_id: None,
        slice_id: None,
        spans: Vec::new(),
        surviving_hunk_ids: Vec::new(),
        renamed,
        reason: Some(reason.to_string()),
    }
}

struct IndexedSideLine<'a> {
    line: u32,
    text: &'a str,
    hunk_id: String,
}

fn collect_side_lines<'a>(hunks: &'a [DiffHunk], side: DiffSide) -> Vec<IndexedSideLine<'a>> {
    let mut out = Vec::new();
    for h in hunks {
        for dl in &h.lines {
            let ln = match (side, dl.kind) {
                (DiffSide::Old, DiffLineKind::Context | DiffLineKind::Del) => dl.old_line,
                (DiffSide::New, DiffLineKind::Context | DiffLineKind::Add) => dl.new_line,
                _ => None,
            };
            if let Some(line) = ln {
                out.push(IndexedSideLine { line, text: &dl.text, hunk_id: h.hunk_id.clone() });
            }
        }
    }
    out
}

fn is_contiguous(win: &[IndexedSideLine<'_>]) -> bool {
    win.windows(2).all(|pair| pair[1].line == pair[0].line.saturating_add(1))
}

fn join_window(win: &[IndexedSideLine<'_>]) -> String {
    win.iter().map(|l| l.text).collect::<Vec<_>>().join("\n")
}

fn extract_exact_span(
    lines: &[IndexedSideLine<'_>],
    start: u32,
    end: u32,
) -> Option<(String, String)> {
    let len = (end.saturating_sub(start) + 1) as usize;
    let pos = lines.iter().position(|l| l.line == start)?;
    let win = lines.get(pos..pos + len)?;
    if !is_contiguous(win) || win.last()?.line != end {
        return None;
    }
    Some((join_window(win), win[0].hunk_id.clone()))
}

fn score_context(
    lines: &[IndexedSideLine<'_>],
    win_start: usize,
    win_end: usize,
    before: &[String],
    after: &[String],
) -> usize {
    let mut score = 0usize;
    for (k, expected) in before.iter().rev().enumerate() {
        let Some(idx) = win_start.checked_sub(k + 1) else {
            break;
        };
        if lines[idx].line + (k as u32 + 1) == lines[win_start].line && lines[idx].text == expected
        {
            score += 1;
        } else {
            break;
        }
    }
    for (k, expected) in after.iter().enumerate() {
        let Some(item) = lines.get(win_end + k) else {
            break;
        };
        if item.line == lines[win_end - 1].line + (k as u32 + 1) && item.text == expected {
            score += 1;
        } else {
            break;
        }
    }
    score
}

fn find_modified_overlap(
    hunks: &[DiffHunk],
    side: DiffSide,
    start: u32,
    end: u32,
) -> Option<(u32, u32, String)> {
    for h in hunks {
        let mut changed_in_span: Vec<u32> = Vec::new();
        for dl in &h.lines {
            let ln = match (side, dl.kind) {
                (DiffSide::New, DiffLineKind::Add) => dl.new_line,
                (DiffSide::Old, DiffLineKind::Del) => dl.old_line,
                _ => None,
            };
            if let Some(l) = ln {
                if l >= start && l <= end {
                    changed_in_span.push(l);
                }
            }
        }
        if let (Some(&first), Some(&last)) = (changed_in_span.first(), changed_in_span.last()) {
            return Some((first, last, h.hunk_id.clone()));
        }
    }
    None
}

fn hunk_changed_quote_sha(h: &DiffHunk) -> String {
    let text = h
        .lines
        .iter()
        .filter(|l| matches!(l.kind, DiffLineKind::Add | DiffLineKind::Del))
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    sha256_hex(text.as_bytes())
}

/// Degrades a rich [`CommentAnchor`] cleanly for an external `ReviewProvider` based on `caps`,
/// appending explicit location citations so anchor context is never silently lost (§7.2).
pub fn degrade_anchor_for_publish(
    anchor: &CommentAnchor,
    caps: &ReviewProviderCaps,
) -> OutboundAnchor {
    match &anchor.target {
        AnchorTarget::Line { path, side, line, .. } => OutboundAnchor {
            path: Some(path.clone()),
            side: Some(*side),
            start_line: Some(*line),
            end_line: Some(*line),
            degraded: false,
            body_suffix: None,
        },
        AnchorTarget::Range { path, side, start_line, end_line, .. } => {
            if caps.multi_line_anchors {
                OutboundAnchor {
                    path: Some(path.clone()),
                    side: Some(*side),
                    start_line: Some(*start_line),
                    end_line: Some(*end_line),
                    degraded: false,
                    body_suffix: None,
                }
            } else {
                OutboundAnchor {
                    path: Some(path.clone()),
                    side: Some(*side),
                    start_line: Some(*end_line),
                    end_line: Some(*end_line),
                    degraded: true,
                    body_suffix: Some(format!("(Applies to {path}:{start_line}-{end_line})")),
                }
            }
        }
        AnchorTarget::Hunk { path, hunk_id } => OutboundAnchor {
            path: caps.file_anchors.then(|| path.clone()),
            side: None,
            start_line: None,
            end_line: None,
            degraded: true,
            body_suffix: Some(format!("(Applies to {path} hunk {hunk_id})")),
        },
        AnchorTarget::MultiHunk { spans } => {
            let primary = &spans[0];
            let siblings = spans[1..]
                .iter()
                .map(|s| format!("{}:{}-{}", s.path, s.start_line, s.end_line))
                .collect::<Vec<_>>()
                .join(", ");
            let start = if caps.multi_line_anchors { primary.start_line } else { primary.end_line };
            OutboundAnchor {
                path: Some(primary.path.clone()),
                side: Some(primary.side),
                start_line: Some(start),
                end_line: Some(primary.end_line),
                degraded: true,
                body_suffix: Some(format!("(Also applies to: {siblings})")),
            }
        }
        AnchorTarget::File { path, .. } => {
            if caps.file_anchors {
                OutboundAnchor {
                    path: Some(path.clone()),
                    side: None,
                    start_line: None,
                    end_line: None,
                    degraded: false,
                    body_suffix: None,
                }
            } else {
                OutboundAnchor {
                    path: None,
                    side: None,
                    start_line: None,
                    end_line: None,
                    degraded: true,
                    body_suffix: Some(format!("(File: {path})")),
                }
            }
        }
        AnchorTarget::Slice { slice_title, member_hunk_ids, .. } => OutboundAnchor {
            path: None,
            side: None,
            start_line: None,
            end_line: None,
            degraded: true,
            body_suffix: Some(format!(
                "(Tour slice '{}': {})",
                slice_title,
                member_hunk_ids.join(", ")
            )),
        },
        AnchorTarget::Change => OutboundAnchor {
            path: None,
            side: None,
            start_line: None,
            end_line: None,
            degraded: false,
            body_suffix: None,
        },
    }
}
