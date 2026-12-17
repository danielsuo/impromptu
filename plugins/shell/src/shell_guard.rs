//! Process-kill safety guards, shell segment splitting, and UID helpers for `shell`.

/// Default timeout for subprocess shell commands (seconds).
pub const DEFAULT_COMMAND_TIMEOUT_SECS: u64 = 120;

const PROTECTED_VAR_REFS: &[&str] = &["PPID", "IMP_SUPERVISOR_PID", "SWARM_MASTER_PID"];

pub fn split_shell_segments(cmd: &str) -> (Vec<&str>, bool) {
    let (mut out, mut q, mut start, mut masked, b, mut i) =
        (Vec::new(), 0u8, 0, false, cmd.as_bytes(), 0);
    while i < b.len() {
        let two = q == 0 && b.get(i + 1) == Some(&b[i]) && matches!(b[i], b'|' | b'&');
        if matches!(b[i], b'\'' | b'"') && (q == 0 || q == b[i]) {
            q ^= b[i];
        } else if q == 0 && (matches!(b[i], b';' | b'|' | b'\n') || two) {
            if !two || b[i] == b'|' {
                masked = true;
            }
            out.push(cmd[start..i].trim());
            i += usize::from(two);
            start = i + 1;
        } else if q == 0 && b[i] == b'&' {
            masked = true;
        }
        i += 1;
    }
    out.push(cmd[start..].trim());
    (out, masked)
}

pub fn strip_cmd_wrappers(seg: &str) -> Vec<&str> {
    let (toks, mut i) = (seg.split_whitespace().collect::<Vec<_>>(), 0);
    while let Some(&f) = toks.get(i) {
        let b = f.rsplit('/').next().unwrap_or(f);
        if f.split_once('=').is_some_and(|(k, _)| {
            !k.is_empty() && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        }) {
            i += 1;
        } else if matches!(b, "env" | "command" | "builtin" | "nohup" | "nice" | "time" | "timeout")
        {
            i += 1;
            while i < toks.len() && toks[i].starts_with('-') {
                i += 1 + usize::from(
                    matches!(
                        toks[i],
                        "-u" | "-C" | "-k" | "-s" | "-n" | "--kill-after" | "--signal"
                    ) && i + 1 < toks.len(),
                );
            }
            if b == "timeout" && toks.get(i).is_some_and(|x| x.as_bytes()[0].is_ascii_digit()) {
                i += 1;
            }
        } else {
            break;
        }
    }
    toks[i..].to_vec()
}

pub use impromptu_host::config::guard::current_uid;

fn push_pid_and_pgid(pids: &mut Vec<u32>, pid: u32) {
    if pid == 0 {
        return;
    }
    if !pids.contains(&pid) {
        pids.push(pid);
    }
    #[cfg(unix)]
    if pid > 1 {
        if let Ok(pg) = nix::unistd::getpgid(Some(nix::unistd::Pid::from_raw(pid as i32))) {
            let raw = pg.as_raw();
            if raw > 1 && !pids.contains(&(raw as u32)) {
                pids.push(raw as u32);
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn proc_ppid(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let tail = stat.rsplit_once(')')?.1;
    tail.split_whitespace().nth(1)?.parse::<u32>().ok()
}

/// Collects protected PIDs/PGIDs (`1`, self, `ppid`, own/parent PGIDs, Linux ancestor PIDs,
/// `IMP_SUPERVISOR_PID` / `SWARM_MASTER_PID`, and `extra`).
pub fn protected_process_pids(extra: &[u32]) -> Vec<u32> {
    let mut pids = vec![1];
    let self_pid = std::process::id();
    push_pid_and_pgid(&mut pids, self_pid);
    #[cfg(unix)]
    {
        let own_pgid = nix::unistd::getpgrp().as_raw();
        if own_pgid > 1 {
            push_pid_and_pgid(&mut pids, own_pgid as u32);
        }
        let ppid = std::os::unix::process::parent_id();
        push_pid_and_pgid(&mut pids, ppid);
    }
    #[cfg(target_os = "linux")]
    {
        let (mut cur, mut seen) = (
            self_pid,
            std::collections::HashSet::from([0u32, 1, self_pid]),
        );
        for _ in 0..16 {
            let Some(next) = proc_ppid(cur) else { break };
            if !seen.insert(next) {
                break;
            }
            push_pid_and_pgid(&mut pids, next);
            cur = next;
        }
    }
    for var in ["IMP_SUPERVISOR_PID", "SWARM_MASTER_PID"] {
        if let Ok(raw) = std::env::var(var) {
            if let Ok(pid) = raw.trim().parse::<u32>() {
                push_pid_and_pgid(&mut pids, pid);
            }
        }
    }
    for &pid in extra {
        push_pid_and_pgid(&mut pids, pid);
    }
    pids.sort_unstable();
    pids
}

pub(crate) use impromptu_host::config::guard::{
    extract_shell_clauses, tokenize_clause, unquote_word,
};

fn cmd_basename(raw: &str) -> String {
    let u = unquote_word(raw);
    u.rsplit('/').next().unwrap_or(&u).to_string()
}

fn references_protected_var(arg: &str) -> bool {
    PROTECTED_VAR_REFS
        .iter()
        .any(|v| arg.contains(&format!("${v}")) || arg.contains(&format!("${{{v}}}")))
}

fn check_kill_args(args: &[String], protected: &[u32]) -> Result<(), String> {
    let (mut saw_dd, mut saw_sig, mut is_list, mut expect_sig) = (false, false, false, false);
    for (idx, raw) in args.iter().enumerate() {
        let arg = unquote_word(raw);
        let arg = arg.trim();
        if expect_sig {
            expect_sig = false;
            saw_sig = true;
            continue;
        }
        if !saw_dd {
            if arg == "--" {
                saw_dd = true;
                continue;
            }
            if matches!(arg, "-l" | "-L" | "--list" | "--table") {
                is_list = true;
                continue;
            }
            if matches!(arg, "-s" | "-n" | "--signal") {
                expect_sig = true;
                continue;
            }
            if arg.starts_with("-s") || arg.starts_with("--signal=") {
                saw_sig = true;
                continue;
            }
            if !saw_sig && arg.starts_with('-') && arg.len() > 1 {
                let tail = &arg[1..];
                if tail.bytes().all(|c| c.is_ascii_alphabetic())
                    || (tail.bytes().all(|c| c.is_ascii_digit()) && idx + 1 < args.len())
                {
                    saw_sig = true;
                    continue;
                }
            }
        }
        if is_list && !saw_dd {
            continue;
        }
        if matches!(arg, "-1" | "0") {
            return Err(format!("Security policy blocked broad kill target '{arg}'"));
        }
        if references_protected_var(arg) {
            return Err(format!(
                "Security policy blocked kill targeting protected variable '{arg}'"
            ));
        }
        if (arg.contains("$(") || arg.contains('`')) && arg.contains("pgrep") {
            return Err("Security policy blocked pattern-based kill '$(pgrep ...)'".into());
        }
        if let Ok(n) = arg.parse::<i64>() {
            let abs = n.unsigned_abs();
            if abs <= u32::MAX as u64 && protected.contains(&(abs as u32)) {
                return Err(format!(
                    "Security policy blocked kill targeting protected PID/PGID '{arg}'"
                ));
            }
        }
    }
    Ok(())
}

fn check_clause_tokens(toks: &[String], protected: &[u32], depth: u8) -> Result<(), String> {
    if depth > 4 || toks.is_empty() {
        return Ok(());
    }
    let unq: Vec<String> = toks.iter().map(|t| unquote_word(t)).collect();
    let placeholders: Vec<String> = unq
        .iter()
        .map(|s| {
            if s.is_empty() || s.contains(char::is_whitespace) {
                "ARG".into()
            } else {
                s.clone()
            }
        })
        .collect();
    let joined = placeholders.join(" ");
    let stripped_len = strip_cmd_wrappers(&joined).len();
    let start = unq.len().saturating_sub(stripped_len);
    let mut i = start;
    while i < unq.len() && matches!(cmd_basename(&unq[i]).as_str(), "sudo" | "doas" | "setsid") {
        i += 1;
        while i < unq.len() && unq[i].starts_with('-') {
            i +=
                1 + usize::from(matches!(unq[i].as_str(), "-u" | "-g" | "-C") && i + 1 < unq.len());
        }
    }
    let Some(cmd) = unq.get(i) else { return Ok(()) };
    let base = cmd_basename(cmd);
    if matches!(base.as_str(), "pkill" | "killall" | "killall5") {
        return Err(format!(
            "Security policy blocked destructive pattern-kill command '{base}'"
        ));
    }
    if base == "kill" {
        return check_kill_args(&toks[i + 1..], protected);
    }
    if base == "xargs" {
        let mut j = i + 1;
        while j < unq.len() && unq[j].starts_with('-') {
            j += 1 + usize::from(
                matches!(
                    unq[j].as_str(),
                    "-n" | "-P" | "-I" | "-d" | "-L" | "-s" | "-E" | "-a"
                ) && j + 1 < unq.len(),
            );
        }
        if let Some(sub) = unq.get(j) {
            let sub_b = cmd_basename(sub);
            if matches!(sub_b.as_str(), "kill" | "pkill" | "killall" | "killall5") {
                return Err(format!(
                    "Security policy blocked dynamic process kill via 'xargs {sub_b}'"
                ));
            }
            return check_clause_tokens(&toks[j..], protected, depth + 1);
        }
    }
    if base == "find" {
        for (idx, a) in unq.iter().enumerate().skip(i + 1) {
            if matches!(a.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
                if let Some(sub) = unq.get(idx + 1) {
                    let sub_b = cmd_basename(sub);
                    if matches!(sub_b.as_str(), "kill" | "pkill" | "killall" | "killall5") {
                        return Err(format!(
                            "Security policy blocked dynamic process kill via 'find {a} {sub_b}'"
                        ));
                    }
                }
                if let Some(rest) = toks.get(idx + 1..) {
                    check_clause_tokens(rest, protected, depth + 1)?;
                }
            }
        }
    }
    if matches!(base.as_str(), "bash" | "sh" | "dash" | "zsh" | "ksh") {
        for (idx, a) in unq.iter().enumerate().skip(i + 1) {
            if a == "-c" || (a.starts_with('-') && a.contains('c') && !a.starts_with("--")) {
                if let Some(script) = unq.get(idx + 1) {
                    guard_kill_depth(script, protected, depth + 1)?;
                }
            }
        }
    }
    if base == "eval" && i + 1 < unq.len() {
        guard_kill_depth(&unq[i + 1..].join(" "), protected, depth + 1)?;
    }
    Ok(())
}

fn guard_kill_depth(cmd: &str, protected: &[u32], depth: u8) -> Result<(), String> {
    if depth > 4 || cmd.trim().is_empty() {
        return Ok(());
    }
    let (clauses, nested) = extract_shell_clauses(cmd);
    for c in clauses {
        let toks = tokenize_clause(c);
        check_clause_tokens(&toks, protected, depth)?;
    }
    for sub in nested {
        guard_kill_depth(sub, protected, depth + 1)?;
    }
    Ok(())
}

/// Rejects destructive pattern kills (`pkill`, `killall`, `kill -9 -1`, `kill 0`) and kills
/// targeting `protected_pids` (self, parent, supervisor, PID 1, or protected PGIDs).
pub fn guard_kill_command(cmd: &str, protected_pids: &[u32]) -> Result<(), String> {
    guard_kill_depth(cmd, protected_pids, 0)
}
