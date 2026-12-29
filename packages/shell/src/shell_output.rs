//! Bounded shell output formatting, line/byte truncation, and private `0o600` spill files.

use crate::spill::{
    ceil_char_boundary, default_tool_output_spill_dir, ensure_private_spill_dir,
    floor_char_boundary, line_spans, write_private_spill_file,
};
pub use crate::spill::prune_spill_dir;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::time::Duration;

pub const MAX_TOOL_OUTPUT_BYTES: usize = 12 * 1024;
const MAX_TOOL_OUTPUT_LINES: usize = 2_000;
const SPILL_NOTICE_RESERVE: usize = 420;
const SPILL_MAX_AGE: Duration = Duration::from_secs(24 * 3600);
const SPILL_MAX_FILES: usize = 256;

static SPILL_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TruncateMode {
    Head,
    Tail,
    HeadTail,
}

pub fn tool_output_spill_dir() -> PathBuf {
    default_tool_output_spill_dir()
}

fn spill_tool_output_in(dir: &Path, full: &str) -> Result<PathBuf, String> {
    ensure_private_spill_dir(dir)?;
    prune_spill_dir(dir, SPILL_MAX_AGE, SPILL_MAX_FILES.saturating_sub(1));
    write_private_spill_file(dir, "output", &SPILL_SEQ, full.as_bytes())
}

fn format_spill_clause(spill: &Result<PathBuf, String>, offset: usize) -> String {
    match spill {
        Ok(p) => {
            let s = p.display();
            format!(
                "full output saved to: {s} — inspect with read_file(file_path=\"{s}\", offset={offset}, limit=500)"
            )
        }
        Err(e) => format!("spill failed: {e}"),
    }
}

fn truncate_with_spill(
    shown_input: &str,
    spill_full: &str,
    mode: TruncateMode,
    max_bytes: usize,
    max_lines: usize,
    line_offset: usize,
    spill_dir: &Path,
) -> String {
    let spans = line_spans(shown_input);
    if shown_input.len() <= max_bytes && spans.len() <= max_lines {
        return shown_input.into();
    }
    let spill = spill_tool_output_in(spill_dir, spill_full);
    let total_lines = line_offset + spans.len();
    let total_bytes = spill_full.len();
    let clause_reserve = format_spill_clause(&spill, total_lines + 1).len() + 200;
    let dyn_reserve = SPILL_NOTICE_RESERVE.max(clause_reserve);
    let reserve = if max_bytes > dyn_reserve + 64 { dyn_reserve } else { 0 };
    let budget = max_bytes - reserve;

    match mode {
        TruncateMode::Head => {
            let (mut end_byte, mut kept) = (0usize, 0usize);
            for &(s, e) in &spans {
                if kept >= max_lines || end_byte + (e - s) > budget {
                    break;
                }
                end_byte = e;
                kept += 1;
            }
            if kept == 0 {
                let cut = floor_char_boundary(shown_input, budget);
                let slice = &shown_input[..cut];
                let line = line_offset + 1;
                let clause = format_spill_clause(&spill, line);
                return format!(
                    "{slice}\n\n... [head truncated: showing line {line} (partial, {} / {total_bytes} bytes), total_lines={total_lines}; {clause}]",
                    slice.len()
                );
            }
            let slice = &shown_input[..end_byte];
            let (start_line, end_line) = (line_offset + 1, line_offset + kept);
            let clause = format_spill_clause(&spill, end_line + 1);
            let sep = if slice.ends_with('\n') { "\n" } else { "\n\n" };
            format!(
                "{slice}{sep}... [head truncated: showing lines {start_line}..={end_line} of {total_lines} ({} / {total_bytes} bytes); {clause}]",
                slice.len()
            )
        }
        TruncateMode::Tail => {
            let (mut start_byte, mut kept) = (shown_input.len(), 0usize);
            for &(s, _) in spans.iter().rev() {
                if kept >= max_lines || shown_input.len() - s > budget {
                    break;
                }
                start_byte = s;
                kept += 1;
            }
            if kept == 0 {
                let cut =
                    ceil_char_boundary(shown_input, shown_input.len().saturating_sub(budget));
                let slice = &shown_input[cut..];
                let clause = format_spill_clause(&spill, 1);
                return format!(
                    "[tail truncated: showing line {total_lines} (partial tail, {} / {total_bytes} bytes), total_lines={total_lines}; {clause}]\n\n{slice}",
                    slice.len()
                );
            }
            let slice = &shown_input[start_byte..];
            let first_idx = spans.len() - kept;
            let (start_line, end_line) = (line_offset + first_idx + 1, line_offset + spans.len());
            let clause = format_spill_clause(&spill, 1);
            format!(
                "[tail truncated: showing lines {start_line}..={end_line} of {total_lines} ({} / {total_bytes} bytes); {clause}]\n\n{slice}",
                slice.len()
            )
        }
        TruncateMode::HeadTail => {
            let head_max_lines = (max_lines / 2).max(usize::from(max_lines > 0));
            let tail_max_lines = max_lines.saturating_sub(head_max_lines);
            let head_budget = budget / 2;
            let tail_budget = budget.saturating_sub(head_budget);

            let (mut head_end, mut head_kept) = (0usize, 0usize);
            for &(s, e) in &spans {
                if head_kept >= head_max_lines || head_end + (e - s) > head_budget {
                    break;
                }
                head_end = e;
                head_kept += 1;
            }

            let (mut tail_start, mut tail_kept) = (shown_input.len(), 0usize);
            for &(s, _) in spans[head_kept..].iter().rev() {
                if tail_kept >= tail_max_lines || shown_input.len() - s > tail_budget {
                    break;
                }
                tail_start = s;
                tail_kept += 1;
            }

            if head_kept > 0 && tail_kept > 0 && head_kept + tail_kept < spans.len() {
                let head_slice = &shown_input[..head_end];
                let tail_slice = &shown_input[tail_start..];
                let (h_start, h_end) = (line_offset + 1, line_offset + head_kept);
                let t_first_idx = spans.len() - tail_kept;
                let (t_start, t_end) =
                    (line_offset + t_first_idx + 1, line_offset + spans.len());
                let omitted_lines = spans.len() - head_kept - tail_kept;
                let omitted_bytes = tail_start.saturating_sub(head_end);
                let clause = format_spill_clause(&spill, h_end + 1);
                let sep = if head_slice.ends_with('\n') { "\n" } else { "\n\n" };
                return format!(
                    "{head_slice}{sep}... [head+tail truncated: showing lines {h_start}..={h_end} and {t_start}..={t_end} of {total_lines} ({omitted_lines} lines / {omitted_bytes} bytes omitted; {clause})]\n\n{tail_slice}"
                );
            }

            let head_cut = floor_char_boundary(shown_input, head_budget);
            let tail_cut = ceil_char_boundary(
                shown_input,
                shown_input.len().saturating_sub(tail_budget).max(head_cut),
            );
            let head_slice = &shown_input[..head_cut];
            let tail_slice = &shown_input[tail_cut..];
            let omitted_bytes = tail_cut.saturating_sub(head_cut);
            let clause = format_spill_clause(&spill, 1);
            format!(
                "{head_slice}\n\n... [head+tail truncated: partial head ({} bytes) + tail ({} bytes) of {total_bytes} bytes, {omitted_bytes} bytes omitted, total_lines={total_lines}; {clause}]\n\n{tail_slice}",
                head_slice.len(),
                tail_slice.len()
            )
        }
    }
}

pub fn truncate_tool_output(output: &str, mode: TruncateMode, spill_dir: Option<&Path>) -> String {
    let default_dir;
    let dir = match spill_dir {
        Some(d) => d,
        None => {
            default_dir = tool_output_spill_dir();
            &default_dir
        }
    };
    truncate_with_spill(output, output, mode, MAX_TOOL_OUTPUT_BYTES, MAX_TOOL_OUTPUT_LINES, 0, dir)
}

pub(crate) fn format_shell_output(
    code: i32,
    stdout: &str,
    stderr: &str,
    spill_dir: Option<&Path>,
    footer: Option<&str>,
    max_output_bytes: Option<usize>,
) -> String {
    let full = format!("exit_code: {code}\nstdout:\n{stdout}\nstderr:\n{stderr}");
    let footer = footer.map(str::trim).filter(|s| !s.is_empty());
    let (reserve_bytes, reserve_lines) = match footer {
        Some(f) => (f.len() + 2, f.lines().count() + 1),
        None => (0, 0),
    };
    let byte_cap = max_output_bytes.map_or(MAX_TOOL_OUTPUT_BYTES, |cap| {
        MAX_TOOL_OUTPUT_BYTES.min(cap)
    });
    let max_bytes = byte_cap.saturating_sub(reserve_bytes);
    let max_lines = MAX_TOOL_OUTPUT_LINES.saturating_sub(reserve_lines);
    let lines = line_spans(&full);
    let mut rendered = if full.len() <= max_bytes && lines.len() <= max_lines {
        full
    } else {
        let header = format!("exit_code: {code}\n");
        let body = &full[header.len()..];
        let default_dir;
        let dir = match spill_dir {
            Some(d) => d,
            None => {
                default_dir = tool_output_spill_dir();
                &default_dir
            }
        };
        let truncated = truncate_with_spill(
            body,
            &full,
            TruncateMode::HeadTail,
            max_bytes.saturating_sub(header.len()),
            max_lines.saturating_sub(1),
            1,
            dir,
        );
        format!("{header}{truncated}")
    };
    if let Some(f) = footer {
        if !rendered.ends_with('\n') {
            rendered.push('\n');
        }
        rendered.push_str(f);
        rendered.push('\n');
    }
    if max_output_bytes.is_some() && rendered.len() > byte_cap {
        let cut = floor_char_boundary(&rendered, byte_cap);
        rendered.truncate(cut);
    }
    rendered
}
