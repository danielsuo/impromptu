//! Resume-first eligibility and session/tape integrity checks for scoped `TaskClaim` workers.

use crate::role_pool::{
    is_context_overflow_error, is_local_tape_scheme, RoleLifecycle, RoleRunReceipt, RoleSlotState,
    RunOutcome,
};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

/// Upper bound on bytes read when validating the first JSONL record of a local tape file.
/// Real session headers include initial plugin/tool state (~180–200 KiB), so 4 MiB leaves ample
/// headroom while preventing unbounded reads on corrupt newline-free files.
const MAX_TAPE_HEADER_PROBE_BYTES: u64 = 4 * 1024 * 1024;

/// Returns `true` when `path` is a readable, non-empty regular file whose first non-empty line
/// fits within [`MAX_TAPE_HEADER_PROBE_BYTES`] and parses as a valid UTF-8 JSON object.
pub(super) fn is_readable_tape_file(path: &Path) -> bool {
    if !std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0) {
        return false;
    }
    let Ok(file) = File::open(path) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    if !meta.is_file() || meta.len() == 0 {
        return false;
    }
    let mut reader = BufReader::new(file.take(MAX_TAPE_HEADER_PROBE_BYTES + 1));
    let mut line = Vec::new();
    let mut total_read: u64 = 0;
    loop {
        line.clear();
        let Ok(n) = reader.read_until(b'\n', &mut line) else {
            return false;
        };
        if n == 0 {
            return false;
        }
        total_read = total_read.saturating_add(n as u64);
        if total_read > MAX_TAPE_HEADER_PROBE_BYTES {
            return false;
        }
        let trimmed = line.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        return trimmed.first() == Some(&b'{')
            && trimmed.last() == Some(&b'}')
            && serde_json::from_slice::<serde::de::IgnoredAny>(trimmed).is_ok();
    }
}

/// Returns `true` when `err` indicates a fatal, unrecoverable context/session/tape failure for
/// which re-dispatch must start a fresh session rather than resuming the prior tape.
pub(super) fn is_unrecoverable_resume_error(err: &str) -> bool {
    if is_context_overflow_error(err) {
        return true;
    }
    let low = err.to_ascii_lowercase();
    [
        "compaction thrash guard tripped",
        "corrupt tape",
        "invalid tape",
        "malformed tape",
        "invalid parent_node_id",
        "pause-checkpoint resumes",
        "plugin 'tape' plugin/hello handshake failed",
    ]
    .iter()
    .any(|needle| low.contains(needle))
}

/// Returns `true` when `slot` carries a verifiable persisted session handle for resume-first
/// retry/re-arm: a non-empty `session_id` for custom external commands (which own their session
/// store), or a readable JSONL tape file on disk for local tape schemes (and non-local schemes
/// that recorded a local tape or an explicit non-default `session_id` distinct from `principal`,
/// since `TaskDispatcher` initializes `session_id = principal` even before any session is saved).
pub(super) fn slot_has_readable_session(
    slot: &RoleSlotState,
    scheme: &str,
    is_custom_cmd: bool,
) -> bool {
    if is_custom_cmd {
        return slot.session_id.as_deref().is_some_and(|s| !s.trim().is_empty());
    }
    if is_local_tape_scheme(scheme) {
        return slot.tape_path.as_deref().is_some_and(|p| is_readable_tape_file(Path::new(p)));
    }
    slot.tape_path.as_deref().is_some_and(|p| is_readable_tape_file(Path::new(p)))
        || slot
            .session_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty() && s != slot.principal)
}

/// Returns `true` when the run receipt corresponding to `slot`'s most recent invocation was
/// launched with `resumed == true`.
pub(super) fn last_slot_run_was_resumed(runs: &[RoleRunReceipt], slot: &RoleSlotState) -> bool {
    if let Some(ref tid) = slot.trace_id {
        if let Some(run) = runs.iter().rev().find(|r| r.trace_id == *tid) {
            return run.resumed;
        }
    }
    runs.iter()
        .rev()
        .find(|r| r.role == slot.role && r.seat == slot.seat && r.principal == slot.principal)
        .is_some_and(|r| r.resumed)
}

/// Returns `true` when `summary` matches the bare unclean process-exit format produced when a
/// child dies without recording a turn-level error (e.g. startup/handshake crash or signal).
pub(super) fn is_bare_unclean_exit_summary(summary: &str) -> bool {
    summary.starts_with("exited with status ") || summary.starts_with("exited uncleanly (")
}

/// Returns `true` when a retired scoped `TaskClaim` slot may be re-armed for resume-first
/// dispatch after its task re-enters `todo` or `in_progress` from a reversible hold status
/// (`approved` peel or `blocked` unblock). Truly terminal statuses (`done`, `cancelled`, etc.)
/// are never re-armed.
pub(super) fn can_rearm_retired_claim_slot(
    slot: &RoleSlotState,
    runs: &[RoleRunReceipt],
    cur_status: Option<&str>,
    stopped_by_parent: bool,
    has_readable_session: bool,
) -> bool {
    if slot.lifecycle != RoleLifecycle::Scoped
        || !slot.retired
        || slot.parked
        || stopped_by_parent
        || !has_readable_session
    {
        return false;
    }
    if !matches!(slot.last_status_seen.as_deref(), Some("approved" | "blocked"))
        || !matches!(cur_status, Some("todo" | "in_progress"))
    {
        return false;
    }
    if slot.last_error.as_deref().is_some_and(is_unrecoverable_resume_error) {
        return false;
    }
    if slot.last_outcome == Some(RunOutcome::Failed)
        && last_slot_run_was_resumed(runs, slot)
        && slot.last_error.as_deref().is_some_and(is_bare_unclean_exit_summary)
    {
        return false;
    }
    matches!(
        slot.last_outcome,
        Some(
            RunOutcome::HandedOff
                | RunOutcome::Interrupted
                | RunOutcome::Failed
                | RunOutcome::Retired
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::role_pool::{PoolBinding, PoolScope};
    use tempfile::TempDir;

    fn sample_slot(outcome: RunOutcome, last_status: &str) -> RoleSlotState {
        RoleSlotState {
            role: "worker".into(),
            seat: 1,
            binding: PoolBinding::TaskClaim,
            lifecycle: RoleLifecycle::Scoped,
            principal: "worker-t1".into(),
            attempt: 1,
            round: 1,
            retired: true,
            trace_id: Some("tr-1".into()),
            last_status_seen: Some(last_status.into()),
            last_outcome: Some(outcome),
            ..Default::default()
        }
    }

    fn sample_run(trace_id: &str, resumed: bool, outcome: RunOutcome) -> RoleRunReceipt {
        RoleRunReceipt {
            role: "worker".into(),
            scope_kind: PoolScope::Task,
            scope_id: "t1".into(),
            scope_title: None,
            thread_id: None,
            seat: 1,
            principal: "worker-t1".into(),
            round: 1,
            attempt: 1,
            resumed,
            resumed_from: None,
            session_id: Some("s1".into()),
            tape_path: None,
            trace_id: trace_id.into(),
            model: None,
            started_at_ms: 1,
            finished_at_ms: Some(2),
            outcome,
            summary: None,
        }
    }

    #[test]
    fn readable_tape_file_accepts_valid_jsonl_and_rejects_missing_or_corrupt() {
        let dir = TempDir::new().unwrap();
        assert!(!is_readable_tape_file(&dir.path().join("missing.jsonl")));
        assert!(!is_readable_tape_file(dir.path()));

        let empty = dir.path().join("empty.jsonl");
        std::fs::write(&empty, b"").unwrap();
        assert!(!is_readable_tape_file(&empty));

        let ws = dir.path().join("ws.jsonl");
        std::fs::write(&ws, b"   \n\t\r\n").unwrap();
        assert!(!is_readable_tape_file(&ws));

        let corrupt = dir.path().join("corrupt.jsonl");
        std::fs::write(&corrupt, b"{not valid json}\n").unwrap();
        assert!(!is_readable_tape_file(&corrupt));

        let truncated = dir.path().join("truncated.jsonl");
        std::fs::write(&truncated, b"{\"header\":1").unwrap();
        assert!(!is_readable_tape_file(&truncated));

        let array = dir.path().join("array.jsonl");
        std::fs::write(&array, b"[1, 2, 3]\n").unwrap();
        assert!(!is_readable_tape_file(&array));

        let binary = dir.path().join("binary.jsonl");
        std::fs::write(&binary, b"{\xff\xfe}\n").unwrap();
        assert!(!is_readable_tape_file(&binary));

        let valid = dir.path().join("valid.jsonl");
        std::fs::write(&valid, b"{\"header\":{\"turns\":0}}\n{\"event\":\"step\"}\n").unwrap();
        assert!(is_readable_tape_file(&valid));

        let large_header = dir.path().join("large_header.jsonl");
        let pad = "a".repeat(250_000);
        std::fs::write(&large_header, format!("{{\"header\":\"{pad}\"}}\n")).unwrap();
        assert!(is_readable_tape_file(&large_header));

        let oversized = dir.path().join("oversized.jsonl");
        let huge = "a".repeat((MAX_TAPE_HEADER_PROBE_BYTES as usize) + 16);
        std::fs::write(&oversized, format!("{{\"header\":\"{huge}\"}}\n")).unwrap();
        assert!(!is_readable_tape_file(&oversized));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let unreadable = dir.path().join("unreadable.jsonl");
            std::fs::write(&unreadable, b"{\"header\":{}}\n").unwrap();
            std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
            let cannot_open = File::open(&unreadable).is_err();
            if cannot_open {
                assert!(!is_readable_tape_file(&unreadable));
            }
            std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    #[test]
    fn unrecoverable_resume_error_distinguishes_fatal_from_recoverable() {
        for fatal in [
            "context overflow: prompt is too long",
            "context_length_exceeded",
            "[compaction thrash guard tripped: 3 compactions]",
            "corrupt tape tool result",
            "invalid parent_node_id: missing",
            "exceeded 3 consecutive pause-checkpoint resumes without forward progress",
            "plugin 'tape' plugin/hello handshake failed: rpc error -32003: rpc call timed out",
        ] {
            assert!(is_unrecoverable_resume_error(fatal), "expected fatal: {fatal}");
        }
        for recoverable in [
            "",
            "[turn step cap reached: step 101 exceeds max_steps_per_turn 100]",
            "[step aborted: cross-tool repeated failure: Command timed out after 90s.]",
            "[model error: all model targets failed: transient 503]",
            "exited with status 1 (exit_code=1)",
        ] {
            assert!(!is_unrecoverable_resume_error(recoverable), "expected recoverable: {recoverable}");
        }
    }

    #[test]
    fn rearm_retired_claim_slot_allows_approved_and_blocked_only() {
        let runs = vec![sample_run("tr-1", false, RunOutcome::HandedOff)];
        let approved = sample_slot(RunOutcome::HandedOff, "approved");
        assert!(can_rearm_retired_claim_slot(&approved, &runs, Some("in_progress"), false, true));
        assert!(can_rearm_retired_claim_slot(&approved, &runs, Some("todo"), false, true));
        assert!(!can_rearm_retired_claim_slot(&approved, &runs, Some("in_progress"), true, true));
        assert!(!can_rearm_retired_claim_slot(&approved, &runs, Some("in_progress"), false, false));

        let blocked = sample_slot(RunOutcome::Retired, "blocked");
        assert!(can_rearm_retired_claim_slot(&blocked, &runs, Some("todo"), false, true));

        for terminal in ["done", "cancelled", "canceled", "shipped", "archived"] {
            let slot = sample_slot(RunOutcome::HandedOff, terminal);
            assert!(!can_rearm_retired_claim_slot(&slot, &runs, Some("todo"), false, true));
        }

        let mut overflow = sample_slot(RunOutcome::Failed, "blocked");
        overflow.last_error = Some("context overflow: too many tokens".into());
        assert!(!can_rearm_retired_claim_slot(&overflow, &runs, Some("todo"), false, true));

        let mut resumed_crash = sample_slot(RunOutcome::Failed, "blocked");
        resumed_crash.last_error = Some("exited with status 1 (exit_code=1)".into());
        let resumed_runs = vec![sample_run("tr-1", true, RunOutcome::Failed)];
        assert!(!can_rearm_retired_claim_slot(
            &resumed_crash,
            &resumed_runs,
            Some("todo"),
            false,
            true
        ));
        let fresh_runs = vec![sample_run("tr-1", false, RunOutcome::Failed)];
        assert!(can_rearm_retired_claim_slot(
            &resumed_crash,
            &fresh_runs,
            Some("todo"),
            false,
            true
        ));

        let mut remote_slot = sample_slot(RunOutcome::Interrupted, "in_progress");
        remote_slot.session_id = Some("worker-t1".into());
        assert!(!slot_has_readable_session(&remote_slot, "mock", false));
        assert!(slot_has_readable_session(&remote_slot, "mock", true));
        remote_slot.session_id = Some("remote-sess-42".into());
        assert!(slot_has_readable_session(&remote_slot, "mock", false));
        assert!(!slot_has_readable_session(&remote_slot, "proc", false));
    }
}
