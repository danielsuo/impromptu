//! Pure reducers summarizing and comparing [`EvalRecord`] outcomes.

use crate::*;
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

pub(crate) fn wall_stats(rows: &[&EvalRecord]) -> (u64, u64, f64) {
    let mut w: Vec<u64> = rows.iter().map(|r| r.wall_ms).collect();
    w.sort_unstable();
    let n = w.len();
    let med = if n == 0 { 0 } else { (w[(n - 1) / 2] + w[n / 2]) / 2 };
    let p95 = w.get((n.saturating_sub(1) * 95) / 100).copied().unwrap_or(0);
    (med, p95, w.iter().sum::<u64>() as f64 / n.max(1) as f64)
}

pub(crate) fn group_by<'a, K: Ord>(
    rows: &'a [EvalRecord],
    key: impl Fn(&'a EvalRecord) -> K,
) -> BTreeMap<K, Vec<&'a EvalRecord>> {
    let mut map: BTreeMap<K, Vec<&'a EvalRecord>> = BTreeMap::new();
    rows.iter().for_each(|r| map.entry(key(r)).or_default().push(r));
    map
}

pub(crate) fn avg_opt<I: Iterator<Item = Option<f64>>>(it: I) -> Option<f64> {
    let (s, n) = it.flatten().fold((0.0, 0usize), |(a, c), v| (a + v, c + 1));
    (n > 0).then_some(s / n as f64)
}

fn mean_tels(rows: &[&EvalRecord]) -> [Option<f64>; 5] {
    let u = |f: fn(&TelemetrySummary) -> Option<u64>| {
        avg_opt(rows.iter().map(|r| f(&r.telemetry).map(|v| v as f64)))
    };
    let c = avg_opt(rows.iter().map(|r| r.telemetry.cost_usd));
    [u(|t| t.tokens_in), u(|t| t.tokens_cached), u(|t| t.tokens_out), c, u(|t| t.turns)]
}

fn agg_cand(candidate_id: &str, rows: &[&EvalRecord]) -> CandidateReport {
    let mut by_task = BTreeMap::<&str, (usize, usize)>::new();
    for r in rows {
        let e = by_task.entry(&r.task_id).or_default();
        (e.0, e.1) = (e.0 + usize::from(r.passed), e.1 + 1);
    }
    let n = by_task.len().max(1) as f64;
    let (wall_ms_median, wall_ms_p95, _) = wall_stats(rows);
    let [mean_tokens_in, mean_tokens_cached, mean_tokens_out, mean_cost_usd, _] = mean_tels(rows);
    CandidateReport {
        candidate_id: candidate_id.into(),
        tasks: by_task.len(),
        trials: rows.len(),
        passed: rows.iter().filter(|r| r.passed).count(),
        pass_at_1: by_task.values().map(|&(p, t)| p as f64 / t as f64).sum::<f64>() / n,
        pass_all_k: by_task.values().filter(|&&(p, t)| t > 0 && p == t).count() as f64 / n,
        wall_ms_median,
        wall_ms_p95,
        mean_tokens_in,
        mean_tokens_cached,
        mean_tokens_out,
        mean_cost_usd,
        criteria: count_criteria(rows.iter().copied()),
    }
}

/// Passed and total trials for each named criterion, so one good score can't hide a bad one.
pub(crate) fn count_criteria<'a>(
    rows: impl Iterator<Item = &'a EvalRecord>,
) -> BTreeMap<String, (usize, usize)> {
    let mut counts = BTreeMap::<String, (usize, usize)>::new();
    for c in rows.flat_map(|r| &r.criteria) {
        let e = counts.entry(c.id.clone()).or_default();
        (e.0, e.1) = (e.0 + usize::from(c.passed), e.1 + 1);
    }
    counts
}

pub(crate) fn summarize_records(records: &[EvalRecord]) -> Vec<CandidateReport> {
    group_by(records, |r| r.candidate_id.as_str())
        .into_iter()
        .map(|(c, r)| agg_cand(c, &r))
        .collect()
}

pub(crate) fn summarize_by_kind(records: &[EvalRecord]) -> Vec<KindCandidateReport> {
    group_by(records, |r| (&r.kind, r.candidate_id.as_str()))
        .into_iter()
        .map(|((k, c), r)| KindCandidateReport { kind: k.clone(), report: agg_cand(c, &r) })
        .collect()
}

pub(crate) fn summarize_task_records(records: &[EvalRecord]) -> Vec<TaskCandidateReport> {
    use TaskCandidateStatus as S;
    group_by(records, |r| (r.task_id.as_str(), r.candidate_id.as_str()))
        .into_iter()
        .map(|((tid, cid), mut rows)| {
            rows.sort_by_key(|r| r.trial);
            let (trials, passed) = (rows.len(), rows.iter().filter(|r| r.passed).count());
            let last = rows[trials - 1];
            let status = match (trials, passed) {
                (t, p) if t > 0 && p == t => S::Pass,
                (_, p) if p > 0 => S::Partial,
                _ if rows.iter().all(|r| !r.setup_ok) => S::SetupFail,
                _ if rows.iter().all(|r| r.timed_out || r.candidate_exit_code == Some(124)) => {
                    S::Timeout
                }
                _ => S::Fail,
            };
            let (wall_ms_median, _, wall_ms_mean) = wall_stats(&rows);
            let [mean_tokens_in, mean_tokens_cached, mean_tokens_out, mean_cost_usd, mean_turns] =
                mean_tels(&rows);
            TaskCandidateReport {
                task_id: tid.into(),
                kind: last.kind.clone(),
                candidate_id: cid.into(),
                trials,
                passed,
                status,
                candidate_exit_code: last.candidate_exit_code,
                grade_exit_code: last.grade_exit_code,
                wall_ms_median,
                wall_ms_mean,
                mean_tokens_in,
                mean_tokens_cached,
                mean_tokens_out,
                mean_turns,
                mean_cost_usd,
            }
        })
        .collect()
}

pub fn build_report(records: &[EvalRecord]) -> EvalReport {
    EvalReport {
        candidates: summarize_records(records),
        by_kind: summarize_by_kind(records),
        per_task: summarize_task_records(records),
    }
}

pub fn parse_utc_timestamp(raw: &str) -> Result<DateTime<Utc>, String> {
    let s = raw.trim();
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%Y%m%dT%H%M%SZ"]
                .into_iter()
                .find_map(|f| NaiveDateTime::parse_from_str(s, f).ok())
                .or_else(|| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()?.and_hms_opt(0, 0, 0))
                .map(|n| n.and_utc())
        })
        .ok_or_else(|| format!("invalid timestamp '{raw}'"))
}

pub type SlicedGrid<'a> = (Vec<String>, Vec<&'a GridTaskEntry>, Vec<EvalRecord>);

pub fn filter_grid_records<'a>(
    grid: &'a EvalGrid,
    q: &GridSliceQuery,
) -> Result<SlicedGrid<'a>, String> {
    let eq = |a: &Option<String>, b: &Option<String>| {
        a.as_deref().is_none_or(|x| b.as_deref() == Some(x))
    };
    let (mut seen, mut candidates) = (BTreeSet::new(), Vec::new());
    for id in q.candidates.iter().chain(grid.candidates.keys().filter(|_| q.candidates.is_empty()))
    {
        if seen.insert(id.as_str()) {
            let s = grid
                .candidates
                .get(id)
                .ok_or_else(|| format!("candidate '{id}' not found in grid"))?;
            if eq(&q.runner, &s.runner)
                && eq(&q.model, &s.model)
                && eq(&q.revision, &s.revision)
                && q.skills.iter().all(|sk| s.skills.contains(sk))
            {
                candidates.push(id.clone());
            }
        }
    }
    let since_dt = q.since.as_deref().map(parse_utc_timestamp).transpose()?;
    let sel: Vec<_> = grid
        .tasks
        .values()
        .filter(|t| {
            (!q.active_only || t.status == GridTaskStatus::Active)
                && q.kind.as_ref().is_none_or(|k| &t.kind == k)
                && (q.task_ids.is_empty() || q.task_ids.contains(&t.task_id))
                && q.filter.as_deref().is_none_or(|f| t.task_id.contains(f))
                && q.tags.iter().all(|req| t.tags.contains(req))
        })
        .collect();
    let cs: BTreeSet<_> = candidates.iter().map(String::as_str).collect();
    let ts: BTreeSet<_> = sel.iter().map(|t| t.task_id.as_str()).collect();
    let mut filtered = Vec::new();
    for c in grid.cells.iter().filter(|c| cs.contains(&*c.candidate_id) && ts.contains(&*c.task_id))
    {
        if let Some(s) = since_dt {
            if c.timestamp.as_deref().map(parse_utc_timestamp).transpose()?.is_none_or(|t| t < s) {
                continue;
            }
        }
        let mut rec = c.record.clone();
        if rec.run_id.is_empty() {
            rec.run_id = c.eval_id.clone().unwrap_or_default();
        }
        rec.wall_ms = c.effective_wall_ms();
        filtered.push(rec);
    }
    Ok((candidates, sel, filtered))
}

pub fn slice_grid(grid: &EvalGrid, q: &GridSliceQuery) -> Result<GridReport, String> {
    let (candidates, sel, filtered) = filter_grid_records(grid, q)?;
    let tc = summarize_task_records(&filtered);
    let tc_map: BTreeMap<_, _> = tc.iter().map(|r| ((&r.task_id, &r.candidate_id), r)).collect();
    let active_tasks = sel.iter().filter(|t| t.status == GridTaskStatus::Active).count();
    let retired_tasks = sel.len() - active_tasks;
    let sum_sel = |recs: &[EvalRecord]| -> Vec<CandidateReport> {
        let by = group_by(recs, |r| r.candidate_id.as_str());
        candidates
            .iter()
            .map(|id| agg_cand(id, by.get(id.as_str()).map_or(&[], Vec::as_slice)))
            .collect()
    };
    let full_summary = sum_sel(&filtered)
        .into_iter()
        .map(|report| {
            let s = &grid.candidates[&report.candidate_id];
            GridCandidateSummary {
                candidate_id: report.candidate_id.clone(),
                runner: s.runner.clone(),
                model: s.model.clone(),
                revision: s.revision.clone(),
                skills: s.skills.clone(),
                config: s.config.clone(),
                spec_hash: s.spec_hash.clone(),
                completed_cells: report.tasks,
                active_tasks,
                retired_tasks,
                report,
            }
        })
        .collect();
    let mut inter_ids = Vec::new();
    let matrix = sel
        .iter()
        .map(|e| {
            let cells: BTreeMap<_, _> = candidates
                .iter()
                .map(|c| (c.clone(), tc_map.get(&(&e.task_id, c)).copied().cloned()))
                .collect();
            if !candidates.is_empty() && cells.values().all(Option::is_some) {
                inter_ids.push(e.task_id.clone());
            }
            GridMatrixRow {
                task_id: e.task_id.clone(),
                kind: e.kind.clone(),
                status: e.status,
                cells,
            }
        })
        .collect();
    let inter_recs: Vec<_> =
        filtered.into_iter().filter(|r| inter_ids.binary_search(&r.task_id).is_ok()).collect();
    Ok(GridReport {
        intersection_summary: sum_sel(&inter_recs),
        candidates,
        total_tasks: sel.len(),
        active_tasks,
        retired_tasks,
        intersection_task_ids: inter_ids,
        full_summary,
        matrix,
    })
}

pub fn compare_grid(grid: &EvalGrid, query: &GridSliceQuery) -> Result<GridCompareReport, String> {
    let report = slice_grid(grid, query)?;
    if report.candidates.len() < 2 {
        return Err("compare requires at least 2 candidates".into());
    }
    let base = &report.intersection_summary[0];
    let rate = |r: &TaskCandidateReport| r.passed as f64 / r.trials.max(1) as f64;
    let inter = &report.intersection_task_ids;
    let shared: Vec<_> =
        report.matrix.iter().filter(|r| inter.binary_search(&r.task_id).is_ok()).collect();
    let deltas = report.intersection_summary[1..]
        .iter()
        .map(|cand| {
            let (mut imp, mut reg, mut unch) = (Vec::new(), Vec::new(), 0);
            for r in &shared {
                if let (Some(a), Some(b)) =
                    (&r.cells[&base.candidate_id], &r.cells[&cand.candidate_id])
                {
                    match rate(b) - rate(a) {
                        d if d > 1e-9 => imp.push(r.task_id.clone()),
                        d if d < -1e-9 => reg.push(r.task_id.clone()),
                        _ => unch += 1,
                    }
                }
            }
            let td =
                |f: fn(&CandidateReport) -> Option<f64>| f(base).zip(f(cand)).map(|(b, c)| c - b);
            CandidateDelta {
                baseline_id: base.candidate_id.clone(),
                candidate_id: cand.candidate_id.clone(),
                shared_tasks: shared.len(),
                baseline_pass_at_1: base.pass_at_1,
                candidate_pass_at_1: cand.pass_at_1,
                delta_pass_at_1: cand.pass_at_1 - base.pass_at_1,
                delta_wall_ms_median: cand.wall_ms_median as i64 - base.wall_ms_median as i64,
                delta_mean_tokens_in: td(|r| r.mean_tokens_in),
                delta_mean_tokens_out: td(|r| r.mean_tokens_out),
                improved_tasks: imp,
                regressed_tasks: reg,
                unchanged_tasks: unch,
            }
        })
        .collect();
    Ok(GridCompareReport { grid: report, deltas })
}

fn fo(v: Option<f64>, p: usize) -> String {
    v.map_or_else(|| "-".into(), |x| format!("{x:.p$}"))
}
fn fp(v: f64) -> String {
    format!("{:.1}%", v * 100.0)
}
const ST: [&str; 5] = ["PASS", "PARTIAL", "TIMEOUT", "SETUP_FAIL", "FAIL"];

#[derive(Clone, Copy)]
struct Col<'a> {
    hdr: &'a str,
    right: bool,
    min_w: usize,
}
const fn col(hdr: &'static str, right: bool, min_w: usize) -> Col<'static> {
    Col { hdr, right, min_w }
}
const CAND_COLS: [Col<'static>; 10] = [
    col("TASKS", true, 5),
    col("TRIAL", true, 6),
    col("PASS@1", true, 7),
    col("PASS^K", true, 7),
    col("MED_MS", true, 9),
    col("P95_MS", true, 9),
    col("TOK_IN", true, 10),
    col("TOK_CACH", true, 10),
    col("TOK_OUT", true, 10),
    col("COST_USD", true, 9),
];

fn render_tsv(out: &mut String, cols: &[Col<'_>], lines: impl IntoIterator<Item = String>) {
    let rows: Vec<Vec<_>> =
        lines.into_iter().map(|l| l.split('\t').map(str::to_owned).collect()).collect();
    let widths: Vec<_> = cols
        .iter()
        .enumerate()
        .map(|(i, c)| {
            c.hdr
                .len()
                .max(c.min_w)
                .max(rows.iter().filter_map(|r| r.get(i).map(String::len)).max().unwrap_or(0))
        })
        .collect();
    for r in std::iter::once(cols.iter().map(|c| c.hdr.to_owned()).collect()).chain(rows) {
        for (i, (cell, (c, &w))) in r.iter().zip(cols.iter().zip(&widths)).enumerate() {
            let sp = if i > 0 { " " } else { "" };
            let _ =
                if c.right { write!(out, "{sp}{cell:>w$}") } else { write!(out, "{sp}{cell:<w$}") };
        }
        out.push('\n');
    }
}

fn cand_cols(r: &CandidateReport, cached: bool) -> String {
    let c = if cached { format!("\t{}", fo(r.mean_tokens_cached, 0)) } else { String::new() };
    let (p1, pk, mi) = (fp(r.pass_at_1), fp(r.pass_all_k), fo(r.mean_tokens_in, 0));
    let (mo, cu) = (fo(r.mean_tokens_out, 0), fo(r.mean_cost_usd, 4));
    format!("{p1}\t{pk}\t{}\t{}\t{mi}{c}\t{mo}\t{cu}", r.wall_ms_median, r.wall_ms_p95)
}

fn cand_tbl<'a>(
    out: &mut String,
    prefix: &[Col<'_>],
    it: impl Iterator<Item = (String, &'a CandidateReport)>,
) {
    let mut cols = prefix.to_vec();
    cols.extend(CAND_COLS);
    let rows = it.map(|(k, r)| format!("{k}\t{}\t{}\t{}", r.tasks, r.trials, cand_cols(r, true)));
    render_tsv(out, &cols, rows);
}

pub fn format_report(report: &EvalReport) -> String {
    let mut out = String::new();
    let cs = report.candidates.iter().map(|r| (r.candidate_id.clone(), r));
    cand_tbl(&mut out, &[col("CANDIDATE", false, 18)], cs);
    if report.by_kind.first().is_some_and(|f| report.by_kind.iter().any(|r| r.kind != f.kind)) {
        out.push('\n');
        let ks =
            report.by_kind.iter().map(|r| (format!("{}\t{}", r.kind, r.candidate_id), &r.report));
        cand_tbl(&mut out, &[col("KIND", false, 8), col("CANDIDATE", false, 18)], ks);
    }
    if report.candidates.iter().any(|r| !r.criteria.is_empty()) {
        out.push('\n');
        let rows = report.candidates.iter().flat_map(|r| {
            r.criteria.iter().map(move |(id, (p, t))| format!("{id}\t{}\t{p}/{t}", r.candidate_id))
        });
        let cols = [col("CRITERION", false, 16), col("CANDIDATE", false, 16), col("PASS", true, 5)];
        render_tsv(&mut out, &cols, rows);
    }
    if !report.per_task.is_empty() {
        out.push('\n');
        let fc = |c: Option<i32>| c.map_or_else(|| "-".into(), |v| v.to_string());
        let rows = report.per_task.iter().map(|r| {
            let ex = format!("{}/{}", fc(r.candidate_exit_code), fc(r.grade_exit_code));
            let (id, k, c, st) = (&r.task_id, &r.kind, &r.candidate_id, ST[r.status as usize]);
            let a = format!("{id}\t{k}\t{c}\t{}/{}", r.passed, r.trials);
            let b = format!("{st}\t{ex}\t{}\t{:.0}", r.wall_ms_median, r.wall_ms_mean);
            let (ti, tc, to) =
                (fo(r.mean_tokens_in, 0), fo(r.mean_tokens_cached, 0), fo(r.mean_tokens_out, 0));
            format!("{a}\t{b}\t{ti}\t{tc}\t{to}\t{}", fo(r.mean_turns, 1))
        });
        render_tsv(
            &mut out,
            &[
                col("TASK", false, 16),
                col("KIND", false, 8),
                col("CANDIDATE", false, 16),
                col("PASS", true, 5),
                col("STATUS", false, 10),
                col("EXIT", true, 7),
                col("MED_MS", true, 8),
                col("MEAN_MS", true, 8),
                col("TOK_IN", true, 10),
                col("TOK_CACH", true, 10),
                col("TOK_OUT", true, 10),
                col("TURNS", true, 6),
            ],
            rows,
        );
    }
    out
}

pub fn format_grid_report(report: &GridReport) -> String {
    let (shared, cands) = (report.intersection_task_ids.len(), report.candidates.join(", "));
    let mut out = format!(
        "Grid: {} task(s) ({} active, {} retired), {shared} shared across [{cands}]\n",
        report.total_tasks, report.active_tasks, report.retired_tasks
    );
    if !report.full_summary.is_empty() {
        fn dash(o: &Option<String>) -> &str {
            o.as_deref().filter(|s| !s.is_empty()).unwrap_or("-")
        }
        out.push_str("\nFull Candidate Summary:\n");
        let rows = report.full_summary.iter().map(|s| {
            let sk = if s.skills.is_empty() { "-".into() } else { s.skills.join(",") };
            let (id, rn, md, rv) =
                (&s.candidate_id, dash(&s.runner), dash(&s.model), dash(&s.revision));
            let cc = cand_cols(&s.report, false);
            format!("{id}\t{rn}\t{md}\t{rv}\t{sk}\t{}/{}\t{cc}", s.completed_cells, s.active_tasks)
        });
        render_tsv(
            &mut out,
            &[
                col("CANDIDATE", false, 18),
                col("RUNNER", false, 8),
                col("MODEL", false, 10),
                col("REVISION", false, 8),
                col("SKILLS", false, 6),
                col("CELLS", true, 9),
                col("PASS@1", true, 7),
                col("PASS^K", true, 7),
                col("MED_MS", true, 9),
                col("P95_MS", true, 9),
                col("TOK_IN", true, 10),
                col("TOK_OUT", true, 10),
                col("COST_USD", true, 9),
            ],
            rows,
        );
    }
    if !report.intersection_summary.is_empty() {
        if shared == 0 {
            out.push_str("\nPaired Intersection (0 shared tasks): —\n");
        } else {
            let _ = writeln!(out, "\nPaired Intersection ({shared} shared task(s)):");
            let is = report.intersection_summary.iter().map(|r| (r.candidate_id.clone(), r));
            cand_tbl(&mut out, &[col("CANDIDATE", false, 18)], is);
        }
    }
    if !report.matrix.is_empty() && !report.candidates.is_empty() {
        out.push('\n');
        let cell = |c: Option<&TaskCandidateReport>| match c {
            None => "—".into(),
            Some(c) if c.trials <= 1 => ST[c.status as usize].into(),
            Some(c) => format!("{} {}/{}", ST[c.status as usize], c.passed, c.trials),
        };
        let rows = report.matrix.iter().map(|r| {
            let get = |c| cell(r.cells.get(c).and_then(Option::as_ref));
            let cs: Vec<_> = report.candidates.iter().map(get).collect();
            format!("{}\t{}\t{}\t{}", r.task_id, r.kind, r.status.as_str(), cs.join("\t"))
        });
        let mut cols = vec![col("TASK", false, 16), col("KIND", false, 8), col("STATE", false, 7)];
        cols.extend(report.candidates.iter().map(|c| Col { hdr: c, right: false, min_w: 10 }));
        render_tsv(&mut out, &cols, rows);
    }
    out
}

pub fn format_compare_report(cmp: &GridCompareReport) -> String {
    let mut out = format_grid_report(&cmp.grid);
    let base = cmp.deltas.first().map_or("-", |d| &d.baseline_id);
    let _ = writeln!(out, "\nPaired Deltas (vs {base}):");
    for d in &cmp.deltas {
        let _ = writeln!(
            out,
            "{} vs {} ({} shared task(s)): Pass@1 {:+.1}% ({:.1}% -> {:.1}%), med_ms {:+}, tok_in {}, tok_out {}, improved={}, regressed={}, unchanged={}",
            d.candidate_id,
            d.baseline_id,
            d.shared_tasks,
            d.delta_pass_at_1 * 100.0,
            d.baseline_pass_at_1 * 100.0,
            d.candidate_pass_at_1 * 100.0,
            d.delta_wall_ms_median,
            fo(d.delta_mean_tokens_in, 0),
            fo(d.delta_mean_tokens_out, 0),
            d.improved_tasks.len(),
            d.regressed_tasks.len(),
            d.unchanged_tasks
        );
        for (lbl, tasks) in [("improved", &d.improved_tasks), ("regressed", &d.regressed_tasks)] {
            if !tasks.is_empty() {
                let _ = writeln!(out, "  {lbl}: {}", tasks.join(", "));
            }
        }
    }
    out
}
