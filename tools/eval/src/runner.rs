//! Process-group command runners, isolated trial execution, telemetry parsing, and artifact
//! capture.

use crate::ablate::{execute_store_topology, StoreTopologyPlan};
use crate::harbor::parse_harbor_reward;
use crate::types::{
    parse_score_file, summarize_criteria, CorpusSplit, FaultDomain, GradeMode, TrialOutcome,
};
use crate::{
    load_tasks_filtered, prepare_grid_run, quote_arg, read_records, write_grid_cell, Candidate,
    EvalRecord, GridCell, GridRunConfig, MeteringSource, PhaseLatencyBreakdown, QualityTelemetry,
    RunConfig, Task, TaskQuery, TelemetrySummary, DEFAULT_TIMEOUT_SECS,
};
use chrono::Utc;
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
use process_wrap::std::{ChildWrapper, CommandWrap};
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{
    ChildStderr as TokioChildStderr, ChildStdin as TokioChildStdin, ChildStdout as TokioChildStdout,
};
use tokio::sync::{Mutex, Semaphore};
use tokio::task::{JoinHandle, JoinSet};

const TIMEOUT_GRACE_SECS: u64 = 5;
const TEARDOWN_TIMEOUT_SECS: u64 = 120;
const AFTER_TRIAL_TIMEOUT_SECS: u64 = 240;
const MAX_INLINE_PROMPT_ENV_BYTES: usize = 128 * 1024;
const MAX_SCRATCH_COPY_DEPTH: usize = 8;

/// Safe host environment variables inherited by candidate processes under `env_clear: true`.
const CANDIDATE_HOST_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "TMPDIR",
    "TZ",
    "SHELL",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "RUSTUP_HOME",
    "CARGO_HOME",
];

/// `EVAL_*` variables permitted to flow from runner/trial `env` into a candidate process.
/// Any other `EVAL_*` key (including `EVAL_TASK_DIR`, `EVAL_ARTIFACT_DIR`, `EVAL_GRID_*`,
/// storage roots, and grader-only paths) is stripped from the candidate environment.
const CANDIDATE_EVAL_ENV_ALLOWLIST: &[&str] = &[
    "EVAL_RUN_ID",
    "EVAL_WORKDIR",
    "EVAL_TASK_ID",
    "EVAL_TASK_KIND",
    "EVAL_CANDIDATE_ID",
    "EVAL_TRIAL",
    "EVAL_TIMEOUT_SECS",
    "EVAL_SEED",
    "EVAL_MODEL",
    "EVAL_AGENT_CONFIG",
    "EVAL_CONFIG_DIR",
    "EVAL_IMPROMPTU_CONFIG",
    "EVAL_STORE_SWARM_CONFIG",
    "EVAL_RUNNER_DEFAULTS",
    "EVAL_PROMPT",
    "EVAL_PROMPT_FILE",
    "EVAL_SCRATCH_DIR",
    "EVAL_TELEMETRY_FILE",
    "EVAL_ABLATION_ARM",
    "EVAL_OVERLAY_ROOT",
    "EVAL_SKILLS_MANIFEST",
    "EVAL_AGENTS_MANIFEST",
    "EVAL_SKILL_ROOTS",
    "EVAL_AGENT_ROOTS",
    "EVAL_OVERLAY_SHA256",
    "EVAL_ACTOR_ID",
    "EVAL_ACTOR_ROLE",
    "EVAL_ACTOR_EFFORT",
    "EVAL_TOPOLOGY_FILE",
];

/// Top-level filenames inside the runner artifact directory that candidate scratch outputs may
/// never overwrite when copied back after candidate exit.
const RUNNER_RESERVED_ARTIFACTS: &[&str] = &[
    "prompt.txt",
    "task.json",
    "candidate.json",
    "rubric.json",
    "score.json",
    "telemetry.json",
    "telemetry.jsonl",
    "metrics.json",
    "setup.stdout",
    "setup.stderr",
    "candidate.stdout",
    "candidate.stderr",
    "grade.stdout",
    "grade.stderr",
    "teardown.stdout",
    "teardown.stderr",
    "after_trial.log",
    "xdg_state",
];

/// Returns `true` when `key` is a runner-only or oracle-bearing `EVAL_*` environment variable that
/// must never be exposed to a candidate process (even via `Candidate.env`).
pub fn is_runner_only_eval_env_key(key: &str) -> bool {
    matches!(
        key,
        "EVAL_TASK_DIR"
            | "EVAL_ARTIFACT_DIR"
            | "EVAL_RUBRIC_FILE"
            | "EVAL_SCORE_FILE"
            | "EVAL_CANDIDATE_STDOUT"
            | "EVAL_TRAJECTORY_FILE"
            | "EVAL_PASSED"
            | "TEST_DIR"
            | "VERIFIER_LOGS_DIR"
            | "HARBOR_VERIFIER_DIR"
            | "HARBOR_LOGS_DIR"
    ) || key.starts_with("EVAL_GRID_")
        || (key.starts_with("EVAL_") && key.ends_with("_ROOT") && key != "EVAL_OVERLAY_ROOT")
}

#[derive(Debug, Clone)]
pub struct ProcessOutput {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CommandEnv<'a> {
    pub cwd: Option<&'a Path>,
    pub env: Option<&'a BTreeMap<String, String>>,
    pub env_clear: bool,
}

fn drain_async<R: AsyncRead + Unpin + Send + 'static>(p: Option<R>) -> JoinHandle<Vec<u8>> {
    tokio::spawn(async move {
        let mut b = Vec::new();
        if let Some(mut r) = p {
            let _ = r.read_to_end(&mut b).await;
        }
        b
    })
}

async fn finish_drain(mut h: JoinHandle<Vec<u8>>, timed_out: bool) -> String {
    let r = if !timed_out {
        h.await
    } else if let Ok(r) = tokio::time::timeout(Duration::from_millis(200), &mut h).await {
        r
    } else {
        h.abort();
        return String::new();
    };
    String::from_utf8_lossy(&r.unwrap_or_default()).into_owned()
}

/// Zero-`unsafe` process-group wrapper around `process_wrap::std::CommandWrap` that reaps the
/// entire group on timeout or `Drop` unless [`Self::disarm`] is called after clean exit
/// (`pre_exec(PR_SET_PDEATHSIG)` is omitted here to remain free of `unsafe`).
struct ChildProcessGroup {
    child: Box<dyn ChildWrapper>,
    pid: u32,
    kill_on_drop: bool,
}

impl ChildProcessGroup {
    fn spawn(cmd: Command, kill_on_drop: bool) -> io::Result<Self> {
        let mut wrap = CommandWrap::from(cmd);
        #[cfg(unix)]
        wrap.wrap(ProcessGroup::leader());
        #[cfg(windows)]
        {
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            wrap.wrap(CreationFlags(CREATE_NEW_PROCESS_GROUP));
            wrap.wrap(JobObject);
        }
        let child = wrap.spawn()?;
        let pid = child.id();
        Ok(Self { child, pid, kill_on_drop })
    }

    fn take_tokio_pipes(
        &mut self,
    ) -> io::Result<(Option<TokioChildStdin>, Option<TokioChildStdout>, Option<TokioChildStderr>)>
    {
        let inner = self.child.inner_mut();
        let stdin = inner.stdin().take().map(TokioChildStdin::from_std).transpose()?;
        let stdout = inner.stdout().take().map(TokioChildStdout::from_std).transpose()?;
        let stderr = inner.stderr().take().map(TokioChildStderr::from_std).transpose()?;
        Ok((stdin, stdout, stderr))
    }

    fn signal_term(&self) {
        #[cfg(unix)]
        let _ = self.child.signal(nix::sys::signal::Signal::SIGTERM as i32);
    }

    fn kill_group(&mut self) {
        if self.child.kill().is_err() {
            let _ = self.child.try_wait();
        }
        #[cfg(unix)]
        if let Ok(raw) = i32::try_from(self.pid) {
            if raw > 1 {
                let pgid = nix::unistd::Pid::from_raw(raw);
                let _ = nix::sys::signal::killpg(pgid, nix::sys::signal::Signal::SIGKILL);
            }
        }
        self.kill_on_drop = false;
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait()
    }

    fn disarm(&mut self) {
        self.kill_on_drop = false;
    }
}

impl Drop for ChildProcessGroup {
    fn drop(&mut self) {
        if self.kill_on_drop {
            self.kill_group();
        }
    }
}

fn std_cmd(program: &Path, args: &[&str], env: CommandEnv<'_>) -> Command {
    let mut c = Command::new(program);
    c.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(d) = env.cwd {
        c.current_dir(d);
    }
    if env.env_clear {
        c.env_clear();
    }
    if let Some(v) = env.env {
        c.envs(v);
    }
    c
}

pub async fn run_command_async(
    program: &Path,
    args: &[&str],
    env_opts: CommandEnv<'_>,
    wall_timeout_secs: u64,
    grace_secs: u64,
    stop_file: Option<&Path>,
) -> Result<ProcessOutput, String> {
    let cmd = std_cmd(program, args, env_opts);
    let mut group = ChildProcessGroup::spawn(cmd, true)
        .map_err(|e| format!("spawn {}: {e}", program.display()))?;
    let (_, out_p, err_p) =
        group.take_tokio_pipes().map_err(|e| format!("pipes {}: {e}", program.display()))?;
    let (out_h, err_h) = (drain_async(out_p), drain_async(err_p));
    let deadline = (wall_timeout_secs > 0)
        .then(|| tokio::time::Instant::now() + Duration::from_secs(wall_timeout_secs));
    let mut timed_out = false;
    let exit_code = loop {
        if let Some(st) =
            group.try_wait().map_err(|e| format!("wait {}: {e}", program.display()))?
        {
            break st.code();
        }
        if let Some(dl) = deadline {
            if tokio::time::Instant::now() >= dl {
                timed_out = true;
                if let Some(sf) = stop_file {
                    let _ = fs::write(sf, "timeout\n");
                }
                group.signal_term();
                let grace_dl = tokio::time::Instant::now() + Duration::from_secs(grace_secs);
                let mut code = None;
                while tokio::time::Instant::now() < grace_dl {
                    if let Ok(Some(st)) = group.try_wait() {
                        code = st.code();
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                group.kill_group();
                if code.is_none() {
                    code = group.wait().ok().and_then(|s| s.code());
                }
                break code;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    group.disarm();
    let (stdout, stderr) =
        tokio::join!(finish_drain(out_h, timed_out), finish_drain(err_h, timed_out));
    Ok(ProcessOutput { exit_code, timed_out, stdout, stderr })
}

// --- Trial execution, telemetry parsing, and artifact capture ---

async fn run_shell(
    script: &str,
    wrapper: Option<&str>,
    env_opts: CommandEnv<'_>,
    timeout: u64,
    dir: &Path,
    stg: Option<&str>,
) -> Result<ProcessOutput, String> {
    let mut owned = env_opts.env.cloned().unwrap_or_default();
    let wrapped;
    let args: Vec<&str> = match wrapper {
        Some(w) if w.contains("{cmd}") => {
            wrapped = w.replace("{cmd}", &quote_arg(script));
            vec!["-c", &wrapped]
        }
        Some(w) => {
            owned.insert("EVAL_CMD".into(), script.into());
            vec!["-c", w, "eval-exec", script]
        }
        None => vec!["-c", script],
    };
    let env = CommandEnv { cwd: env_opts.cwd, env: Some(&owned), env_clear: env_opts.env_clear };
    let out =
        run_command_async(Path::new("sh"), &args, env, timeout, TIMEOUT_GRACE_SECS, None).await?;
    if let Some(s) = stg {
        fs::write(dir.join(format!("{s}.stdout")), &out.stdout)
            .and_then(|()| fs::write(dir.join(format!("{s}.stderr")), &out.stderr))
            .map_err(|e| format!("write {s} logs: {e}"))?;
    }
    Ok(out)
}

fn write_json<T: Serialize>(path: &Path, val: &T) -> Result<(), String> {
    let s = serde_json::to_string_pretty(val).map_err(|e| format!("serialize: {e}"))?;
    fs::write(path, format!("{s}\n")).map_err(|e| format!("write {}: {e}", path.display()))
}

fn nz_str<'a>(m: &'a serde_json::Map<String, Value>, k: &str) -> Option<&'a str> {
    m.get(k).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty())
}

fn stage_err(label: &str, verb: &str, o: &ProcessOutput) -> Option<String> {
    o.timed_out
        .then(|| format!("{label} timed out"))
        .or_else(|| (o.exit_code != Some(0)).then(|| format!("{label} {verb} {:?}", o.exit_code)))
}

fn max_opt_u64(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (x, y) => x.or(y),
    }
}

fn max_opt_f64(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (x, y) => x.or(y),
    }
}

fn has_metered_totals(t: &TelemetrySummary) -> bool {
    t.tokens_in.is_some()
        || t.tokens_cached.is_some()
        || t.tokens_out.is_some()
        || t.tokens_thought.is_some()
        || t.cost_usd.is_some()
}

fn has_any_metered_field(t: &TelemetrySummary) -> bool {
    has_metered_totals(t) || t.turns.is_some()
}

/// Applies a monotonic non-lowering floor from `floor` onto `dst` (used when merging
/// candidate-writable streams so a lower/zero `eval.telemetry` line cannot erase observed usage).
fn apply_telemetry_floor(dst: &mut TelemetrySummary, floor: &TelemetrySummary) {
    dst.tokens_in = max_opt_u64(dst.tokens_in, floor.tokens_in);
    dst.tokens_cached = max_opt_u64(dst.tokens_cached, floor.tokens_cached);
    if let (Some(ti), Some(tc)) = (dst.tokens_in, dst.tokens_cached) {
        dst.tokens_cached = Some(tc.min(ti));
    }
    dst.tokens_out = max_opt_u64(dst.tokens_out, floor.tokens_out);
    dst.tokens_thought = max_opt_u64(dst.tokens_thought, floor.tokens_thought);
    dst.cost_usd = max_opt_f64(dst.cost_usd, floor.cost_usd);
    dst.turns = max_opt_u64(dst.turns, floor.turns);
    if has_any_metered_field(dst) && dst.metering_source.is_none() {
        dst.metering_source = Some(MeteringSource::SelfReported);
    }
}

/// Overlays an authoritative runner-owned ledger onto candidate-reported telemetry.
/// Candidate-written `eval.telemetry` can never lower, zero, or inflate runner-measured totals.
fn merge_with_runner_ledger(
    mut cand: TelemetrySummary,
    runner: TelemetrySummary,
) -> TelemetrySummary {
    if !has_any_metered_field(&runner) {
        return cand;
    }
    let runner_has_totals = has_metered_totals(&runner);
    if runner_has_totals {
        cand.tokens_in = runner.tokens_in;
        cand.tokens_cached = runner.tokens_cached;
        cand.tokens_out = runner.tokens_out;
        cand.tokens_thought = runner.tokens_thought;
        cand.cost_usd = runner.cost_usd;
    }
    cand.turns = runner.turns.or(cand.turns);
    cand.phases = runner.phases.or(cand.phases);
    cand.quality = runner.quality.or(cand.quality);
    let p = runner.trajectory_path.or(runner.tape_path).or(cand.trajectory_path).or(cand.tape_path);
    (cand.trajectory_path, cand.tape_path) = (p.clone(), p);
    if runner_has_totals || !has_metered_totals(&cand) {
        cand.metering_source = Some(MeteringSource::RuntimeLedger);
    }
    cand
}

pub(crate) fn scan_telemetry(
    stdout: &[u8],
    sidecar: Option<&Path>,
) -> (TelemetrySummary, Option<String>, Option<String>) {
    let mut sidecar_err = None;
    let side = match sidecar {
        Some(p) => match fs::read_to_string(p) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => {
                let msg = format!("read telemetry sidecar {}: {e}", p.display());
                eprintln!("[eval] warning: {msg}");
                sidecar_err = Some(msg);
                String::new()
            }
        },
        None => String::new(),
    };
    let stdout_str = String::from_utf8_lossy(stdout);
    // Deduplicate lines mirrored across stdout and sidecar without dropping two legitimately
    // identical plain usage rows emitted inside the same stream.
    let mut stdout_counts: HashMap<&str, usize> = HashMap::new();
    let (mut sums, mut skip, mut err) =
        ([TelemetrySummary::default(), TelemetrySummary::default()], None, sidecar_err);
    let lines =
        stdout_str.lines().map(|l| (l.trim(), false)).chain(side.lines().map(|l| (l.trim(), true)));
    for (line, from_sidecar) in lines {
        if !line.starts_with('{') {
            continue;
        }
        if from_sidecar {
            if let Some(rem) = stdout_counts.get_mut(line).filter(|c| **c > 0) {
                *rem -= 1;
                continue;
            }
        } else {
            *stdout_counts.entry(line).or_insert(0) += 1;
        }
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let is_ev = obj.get("event").or_else(|| obj.get("kind")).and_then(Value::as_str)
            == Some("eval.telemetry");
        let p = if is_ev {
            obj.get("payload").and_then(Value::as_object).unwrap_or(&obj)
        } else {
            &obj
        };
        let t = &mut sums[usize::from(is_ev)];
        let toks = [
            p.get("tokens_in"),
            p.get("tokens_cached"),
            p.get("tokens_out"),
            p.get("tokens_thought"),
        ]
        .map(|v| v.and_then(Value::as_u64));
        for (dst, val) in [
            (&mut t.tokens_in, toks[0]),
            (&mut t.tokens_cached, toks[1]),
            (&mut t.tokens_out, toks[2]),
            (&mut t.tokens_thought, toks[3]),
        ] {
            if let Some(v) = val {
                *dst = Some(if is_ev {
                    dst.map_or(v, |prev| prev.max(v))
                } else {
                    dst.unwrap_or(0).saturating_add(v)
                });
            }
        }
        if let Some(c) =
            p.get("cost_usd").and_then(Value::as_f64).filter(|c| c.is_finite() && *c >= 0.0)
        {
            t.cost_usd = Some(if is_ev {
                t.cost_usd.map_or(c, |prev| prev.max(c))
            } else {
                t.cost_usd.unwrap_or(0.0) + c
            });
        }
        let sf = |k| obj.get(k).or_else(|| p.get(k)).and_then(Value::as_str).map(Into::into);
        let row_turns = obj.get("turns").or_else(|| p.get("turns")).and_then(Value::as_u64);
        t.turns = max_opt_u64(t.turns, row_turns);
        t.tape_path = sf("tape_path").or_else(|| t.tape_path.take());
        t.trajectory_path = sf("trajectory_path").or_else(|| t.trajectory_path.take());
        if let Some(ph) = obj
            .get("phases")
            .or_else(|| p.get("phases"))
            .and_then(|v| serde_json::from_value::<PhaseLatencyBreakdown>(v.clone()).ok())
        {
            t.phases = Some(ph);
        }
        if let Some(ql) = obj
            .get("quality")
            .or_else(|| p.get("quality"))
            .and_then(|v| serde_json::from_value::<QualityTelemetry>(v.clone()).ok())
        {
            t.quality = Some(ql);
        }
        if let Some(steps) = obj.get("steps").or_else(|| p.get("steps")).and_then(Value::as_u64) {
            let q = t.quality.get_or_insert_with(QualityTelemetry::default);
            q.steps = max_opt_u64(q.steps, Some(steps));
        }
        if is_ev && skip.is_none() && p.get("skip_grade").and_then(Value::as_bool) == Some(true) {
            let dr = nz_str(&obj, "done_reason").or_else(|| nz_str(p, "done_reason"));
            skip = Some(dr.map_or("early_failure: skip_grade".into(), |r| {
                format!("early_failure: done_reason={r}")
            }));
        }
        if is_ev && p.get("ok").and_then(Value::as_bool) == Some(false) {
            err = nz_str(p, "error").map(Into::into).or(err);
        }
    }
    let [pl, ev] = sums;
    let mut tel = TelemetrySummary::default();
    apply_telemetry_floor(&mut tel, &pl);
    apply_telemetry_floor(&mut tel, &ev);
    tel.phases = ev.phases.or(pl.phases);
    tel.quality = match (ev.quality, pl.quality) {
        (Some(mut eq), Some(pq)) => {
            eq.steps = max_opt_u64(eq.steps, pq.steps);
            Some(eq)
        }
        (eq, pq) => eq.or(pq),
    };
    let p = ev.trajectory_path.or(ev.tape_path).or(pl.trajectory_path).or(pl.tape_path);
    (tel.trajectory_path, tel.tape_path) = (p.clone(), p);
    (tel, skip, err)
}

fn extract_command_text<'a>(
    ev: &'a Value,
    payload: Option<&'a serde_json::Map<String, Value>>,
) -> Option<&'a str> {
    let pv = ev.get("payload");
    ev.get("command")
        .or_else(|| ev.get("cmd"))
        .or_else(|| payload.and_then(|p| p.get("command").or_else(|| p.get("cmd"))))
        .or_else(|| pv.and_then(|p| p.pointer("/args/command")))
        .or_else(|| pv.and_then(|p| p.pointer("/input/command")))
        .or_else(|| pv.and_then(|p| p.pointer("/call/args/command")))
        .or_else(|| ev.pointer("/args/command"))
        .or_else(|| ev.pointer("/input/command"))
        .or_else(|| ev.pointer("/call/args/command"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_shell_runner_tool(lower: &str) -> bool {
    matches!(lower, "run_shell_command" | "bash" | "shell" | "sh" | "exec")
        || lower.ends_with("_shell")
        || lower.ends_with("_exec")
}

fn is_build_test_command(cmd: &str) -> bool {
    let lower = cmd.to_ascii_lowercase();
    let has_verb = [
        "cargo test",
        "cargo check",
        "cargo clippy",
        "cargo build",
        "bazel test",
        "bazel build",
        "bazel run",
        "pytest",
        "go test",
        "go build",
        "npm test",
        "npm run test",
        "npm run build",
        "pnpm test",
        "yarn test",
        "ctest",
        "ninja",
        "verify",
        "doctor",
        "pre_push_audit",
    ]
    .iter()
    .any(|pat| lower.contains(pat));
    if has_verb {
        return true;
    }
    lower.split(['&', '|', ';', '\n']).any(|seg| {
        let toks: Vec<&str> = seg.split_whitespace().collect();
        let non_build_bin = matches!(
            toks.first().copied(),
            Some(
                "ls" | "cat"
                    | "head"
                    | "tail"
                    | "grep"
                    | "rg"
                    | "sed"
                    | "awk"
                    | "find"
                    | "echo"
                    | "printf"
                    | "git"
                    | "jj"
                    | "hg"
                    | "test"
                    | "["
            )
        );
        (!non_build_bin && matches!(toks.get(1).copied(), Some("test" | "build" | "check")))
            || toks.iter().any(|tok| {
                matches!(*tok, "build" | "lint" | "make" | "tsc" | "pytest" | "ctest")
                    || tok.ends_with("_test")
                    || tok.ends_with("-test")
            })
    })
}

fn is_build_test_invocation(name: &str, cmd: Option<&str>) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if is_shell_runner_tool(&lower) {
        return cmd.is_some_and(is_build_test_command);
    }
    matches!(lower.as_str(), "cargo" | "bazel" | "test" | "pytest" | "ctest" | "ninja" | "make")
        || lower.contains("test")
        || lower.contains("build")
        || lower.contains("bazel")
        || lower.contains("verify")
}

fn parse_severity_counts(text: &str, q: &mut QualityTelemetry) {
    for tok in text.split(|c: char| !c.is_ascii_alphanumeric()) {
        match tok {
            "P0" => q.defects_p0 += 1,
            "P1" => q.defects_p1 += 1,
            "P2" => q.defects_p2 += 1,
            "P3" => q.defects_p3 += 1,
            _ => {}
        }
    }
}

fn parse_review_value(v: &Value, q: &mut QualityTelemetry) -> Option<bool> {
    if let Some(s) = v.as_str() {
        return parse_review_body_str(s, q);
    }
    if !v.is_object() {
        return None;
    }
    q.review_rounds += 1;
    let verdict =
        v.get("verdict").and_then(Value::as_str).unwrap_or("").trim().to_ascii_lowercase();
    let is_changes =
        matches!(verdict.as_str(), "changes_requested" | "changes" | "reject" | "rejected");
    if is_changes {
        q.changes_requested_rounds += 1;
    }
    if let Some(arr) = v.get("findings").and_then(Value::as_array) {
        for f in arr {
            match f
                .get("severity")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_uppercase()
                .as_str()
            {
                "P0" => q.defects_p0 += 1,
                "P1" => q.defects_p1 += 1,
                "P2" => q.defects_p2 += 1,
                "P3" => q.defects_p3 += 1,
                _ => {}
            }
        }
    }
    Some(is_changes)
}

fn parse_review_body_str(raw_body: &str, q: &mut QualityTelemetry) -> Option<bool> {
    if let Ok(v) = serde_json::from_str::<Value>(raw_body) {
        if v.is_object() {
            return parse_review_value(&v, q);
        }
    }
    let lower = raw_body.to_ascii_lowercase();
    if lower.contains("changes_requested") || lower.contains("verdict: changes") {
        q.review_rounds += 1;
        q.changes_requested_rounds += 1;
        parse_severity_counts(raw_body, q);
        Some(true)
    } else if lower.contains("approved") || lower.contains("verdict: approve") {
        q.review_rounds += 1;
        parse_severity_counts(raw_body, q);
        Some(false)
    } else {
        parse_severity_counts(raw_body, q);
        None
    }
}

#[derive(Default)]
struct EventTelAcc {
    phases: PhaseLatencyBreakdown,
    quality: QualityTelemetry,
    llm_ms: u64,
    has_llm: bool,
    tool_ms: u64,
    has_tool: bool,
    build_test_ms: u64,
    has_build: bool,
    review_ms: u64,
    has_review_ms: bool,
    rework_ms: u64,
    has_rework_ms: bool,
    ttft_sum: u64,
    ttft_cnt: u64,
    thought_sum: u64,
    has_thought: bool,
    saw_node_reviews: bool,
    board_msgs: Vec<String>,
    consecutive_tool_errs: u64,
    in_rework: bool,
}

fn ev_u64(
    ev: &Value,
    payload: Option<&serde_json::Map<String, Value>>,
    keys: &[&str],
) -> Option<u64> {
    keys.iter().find_map(|k| {
        ev.get(*k).or_else(|| payload.and_then(|p| p.get(*k))).and_then(Value::as_u64)
    })
}

fn fold_telemetry_event(acc: &mut EventTelAcc, ev: &Value) {
    let kind = ev.get("kind").or_else(|| ev.get("event")).and_then(Value::as_str).unwrap_or("");
    let payload = ev.get("payload").and_then(Value::as_object);
    let is_reviewer = ev.get("actor").and_then(Value::as_str).unwrap_or("").starts_with("reviewer");
    match kind {
        "step.done" => {
            acc.quality.steps = Some(acc.quality.steps.unwrap_or(0).saturating_add(1));
            if let Some(m) = ev_u64(ev, payload, &["model_ms"]) {
                acc.llm_ms = acc.llm_ms.saturating_add(m);
                acc.has_llm = true;
                if is_reviewer {
                    acc.review_ms = acc.review_ms.saturating_add(m);
                    acc.has_review_ms = true;
                } else if acc.in_rework {
                    acc.rework_ms = acc.rework_ms.saturating_add(m);
                    acc.has_rework_ms = true;
                }
            }
            if let Some(t) = ev_u64(ev, payload, &["ttft_ms"]) {
                acc.ttft_sum = acc.ttft_sum.saturating_add(t);
                acc.ttft_cnt += 1;
            }
            if let Some(th) = ev_u64(ev, payload, &["tokens_thought"]) {
                acc.thought_sum = acc.thought_sum.saturating_add(th);
                acc.has_thought = true;
            }
        }
        "tool.done" | "tool" | "tool_call_finished" => {
            acc.quality.tool_calls += 1;
            let ok = ev
                .get("output")
                .and_then(|o| o.get("is_error"))
                .and_then(Value::as_bool)
                .map(|e| !e)
                .or_else(|| payload.and_then(|p| p.get("ok")).and_then(Value::as_bool))
                .or_else(|| ev.get("status").and_then(Value::as_str).map(|s| s == "ok"))
                .unwrap_or_else(|| payload.and_then(|p| p.get("error")).is_none_or(Value::is_null));
            if !ok {
                acc.quality.tool_errors += 1;
                acc.consecutive_tool_errs += 1;
                if acc.consecutive_tool_errs == 2 {
                    acc.quality.retry_loops += 1;
                }
                if ev.to_string().contains("CAS") {
                    acc.quality.cas_errors += 1;
                }
            } else {
                acc.consecutive_tool_errs = 0;
            }
            let tool_name = ev
                .get("tool")
                .or_else(|| ev.get("tool_name"))
                .or_else(|| payload.and_then(|p| p.get("tool")))
                .and_then(Value::as_str)
                .unwrap_or("");
            if tool_name == "task_review" {
                let s = ev.to_string().to_ascii_lowercase();
                if s.contains("changes") {
                    acc.in_rework = true;
                } else if s.contains("approve") {
                    acc.in_rework = false;
                }
            }
            let cmd_text = extract_command_text(ev, payload);
            if let Some(d) = ev_u64(ev, payload, &["tool_ms", "duration_ms"]) {
                acc.tool_ms = acc.tool_ms.saturating_add(d);
                acc.has_tool = true;
                if is_build_test_invocation(tool_name, cmd_text) {
                    acc.build_test_ms = acc.build_test_ms.saturating_add(d);
                    acc.has_build = true;
                }
                if is_reviewer {
                    acc.review_ms = acc.review_ms.saturating_add(d);
                    acc.has_review_ms = true;
                } else if acc.in_rework || !ok {
                    acc.rework_ms = acc.rework_ms.saturating_add(d);
                    acc.has_rework_ms = true;
                }
            }
        }
        "turn.denied" => acc.quality.turn_denied += 1,
        "store.node" => {
            if ev.get("node_kind").and_then(Value::as_str) == Some("review") {
                acc.saw_node_reviews = true;
                if let Some(body_val) = ev.get("body") {
                    if let Some(is_changes) = parse_review_value(body_val, &mut acc.quality) {
                        acc.in_rework = is_changes;
                    }
                }
            }
        }
        "board.message" => {
            if let Some(t) = ev.get("text").and_then(Value::as_str) {
                acc.board_msgs.push(t.to_string());
            }
        }
        _ => {}
    }
}

pub fn extract_phase_quality_from_events(
    events: &[Value],
    wall_ms: u64,
    boot_ms_hint: Option<u64>,
    failure_category: Option<&str>,
) -> (Option<PhaseLatencyBreakdown>, Option<QualityTelemetry>) {
    let mut acc = EventTelAcc {
        phases: PhaseLatencyBreakdown { boot_ms: boot_ms_hint, ..Default::default() },
        quality: QualityTelemetry {
            failure_category: failure_category.map(Into::into),
            ..Default::default()
        },
        ..Default::default()
    };
    for ev in events {
        fold_telemetry_event(&mut acc, ev);
    }
    if !acc.saw_node_reviews {
        for msg in &acc.board_msgs {
            if msg.contains("review:") && msg.contains("[task]") {
                acc.quality.review_rounds += 1;
                if msg.contains("review: changes") {
                    acc.quality.changes_requested_rounds += 1;
                }
            } else if msg.contains("<reviewer>") {
                parse_severity_counts(msg, &mut acc.quality);
            }
        }
    }
    if acc.quality.changes_requested_rounds > 0 {
        acc.quality.retry_loops = acc.quality.retry_loops.max(acc.quality.changes_requested_rounds);
    }
    acc.phases.llm_wait_ms = acc.has_llm.then_some(acc.llm_ms);
    if acc.ttft_cnt > 0 {
        acc.phases.ttft_ms_sum = Some(acc.ttft_sum);
        acc.phases.ttft_count = acc.ttft_cnt;
    }
    acc.phases.tool_ms = acc.has_tool.then_some(acc.tool_ms);
    acc.phases.build_test_ms = acc.has_build.then_some(acc.build_test_ms);
    acc.phases.review_ms = acc.has_review_ms.then_some(acc.review_ms);
    acc.phases.retry_rework_ms = acc.has_rework_ms.then_some(acc.rework_ms);
    acc.quality.tokens_thought = acc.has_thought.then_some(acc.thought_sum);
    if wall_ms > 0 && acc.has_llm && (acc.has_tool || acc.quality.tool_calls == 0) {
        let accounted =
            boot_ms_hint.unwrap_or(0).saturating_add(acc.llm_ms).saturating_add(acc.tool_ms);
        acc.phases.queue_overhead_ms = Some(wall_ms.saturating_sub(accounted));
    }
    let any_phase = acc.phases.boot_ms.is_some()
        || acc.phases.llm_wait_ms.is_some()
        || acc.phases.tool_ms.is_some()
        || acc.phases.queue_overhead_ms.is_some();
    let any_quality = acc.quality.tool_calls > 0
        || acc.quality.review_rounds > 0
        || acc.quality.turn_denied > 0
        || acc.quality.steps.is_some()
        || acc.quality.tokens_thought.is_some()
        || acc.quality.failure_category.is_some();
    (any_phase.then_some(acc.phases), any_quality.then_some(acc.quality))
}

pub fn extract_trajectory_telemetry(
    traj_path: &Path,
    wall_ms: u64,
    boot_ms_hint: Option<u64>,
    failure_category: Option<&str>,
) -> (Option<PhaseLatencyBreakdown>, Option<QualityTelemetry>) {
    let Ok(raw) = fs::read_to_string(traj_path) else {
        return (None, None);
    };
    let events: Vec<Value> = raw
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with('{'))
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect();
    if events.is_empty() {
        return (None, None);
    }
    extract_phase_quality_from_events(&events, wall_ms, boot_ms_hint, failure_category)
}

fn preserve_trajectory(wd: &Path, dir: &Path, t: &mut TelemetrySummary, err: &mut Option<String>) {
    let Some(raw) = t.trajectory_path.as_deref().or(t.tape_path.as_deref()) else {
        return;
    };
    let src = if Path::new(raw).is_relative() { wd.join(raw) } else { PathBuf::from(raw) };
    let dest = dir.join("trajectory.jsonl");
    if !src.is_file() {
        return;
    }
    if src != dest {
        if let Err(e) = fs::copy(&src, &dest) {
            err.get_or_insert_with(|| format!("preserve trajectory {}: {e}", src.display()));
            return;
        }
    }
    let s = Some(dest.display().to_string());
    (t.trajectory_path, t.tape_path) = (s.clone(), s);
}

#[derive(Clone)]
pub(crate) enum TrialDriver {
    Shell,
    StoreTopology(Arc<StoreTopologyPlan>),
}

pub(crate) struct SingleTrialSpec {
    pub run_id: String,
    pub artifacts_root: PathBuf,
    pub timeout_secs: Option<u64>,
    pub extra_env: BTreeMap<String, String>,
    pub task: Task,
    pub candidate: Candidate,
    pub trial: u32,
    pub driver: TrialDriver,
    pub task_hash: Option<String>,
    pub split: Option<CorpusSplit>,
    pub model_id: Option<String>,
    pub protocol_id: Option<String>,
    pub protocol_spec_hash: Option<String>,
    pub resolved_digest: Option<String>,
}

#[derive(Default)]
struct TrialMeta {
    task_hash: Option<String>,
    split: Option<CorpusSplit>,
    model_id: Option<String>,
    protocol_id: Option<String>,
    protocol_spec_hash: Option<String>,
    resolved_digest: Option<String>,
}

#[derive(Clone)]
enum PersistMode {
    None,
    Jsonl(Arc<Mutex<File>>),
    Grid(PathBuf, Arc<BTreeMap<String, String>>),
}

struct TrialCtx {
    run_id: String,
    artifacts_root: PathBuf,
    after_trial_cmd: Option<String>,
    timeout_secs: Option<u64>,
    extra_env: BTreeMap<String, String>,
    persist: PersistMode,
}

fn build_candidate_env(
    trial_env: &BTreeMap<String, String>,
    cand_env: &BTreeMap<String, String>,
    prompt: &str,
    scratch: &Path,
    prompt_file: &Path,
    self_tel_file: &Path,
) -> BTreeMap<String, String> {
    let mut c_env = BTreeMap::new();
    for key in CANDIDATE_HOST_ENV_ALLOWLIST {
        if let Ok(val) = std::env::var(key) {
            c_env.insert((*key).into(), val);
        }
    }
    for (k, v) in trial_env {
        if is_runner_only_eval_env_key(k)
            || (k.starts_with("EVAL_") && !CANDIDATE_EVAL_ENV_ALLOWLIST.contains(&k.as_str()))
        {
            continue;
        }
        c_env.insert(k.clone(), v.clone());
    }
    for (k, v) in cand_env {
        if is_runner_only_eval_env_key(k) {
            continue;
        }
        c_env.insert(k.clone(), v.clone());
    }
    c_env
        .entry("XDG_STATE_HOME".into())
        .or_insert_with(|| scratch.join("xdg_state").display().to_string());
    if prompt.len() <= MAX_INLINE_PROMPT_ENV_BYTES {
        c_env.insert("EVAL_PROMPT".into(), prompt.to_string());
    } else {
        c_env.remove("EVAL_PROMPT");
    }
    c_env.insert("EVAL_SCRATCH_DIR".into(), scratch.display().to_string());
    c_env.insert("EVAL_PROMPT_FILE".into(), prompt_file.display().to_string());
    c_env.insert("EVAL_TELEMETRY_FILE".into(), self_tel_file.display().to_string());
    c_env
}

fn copy_scratch_artifacts(src: &Path, dst: &Path, depth: usize, err: &mut Option<String>) {
    if depth > MAX_SCRATCH_COPY_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(src) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if depth == 0 && name.to_str().is_some_and(|n| RUNNER_RESERVED_ARTIFACTS.contains(&n)) {
            continue;
        }
        // Prevent candidates from pre-planting Harbor verifier outputs (`logs/verifier/*`).
        if depth == 1
            && src.file_name().and_then(|n| n.to_str()) == Some("logs")
            && name.to_str() == Some("verifier")
        {
            continue;
        }
        let src_path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&src_path) else {
            continue;
        };
        let ft = meta.file_type();
        if ft.is_symlink() {
            continue;
        }
        let dst_path = dst.join(&name);
        if ft.is_dir() {
            if let Err(e) = fs::create_dir_all(&dst_path) {
                err.get_or_insert_with(|| format!("mkdir {}: {e}", dst_path.display()));
                continue;
            }
            copy_scratch_artifacts(&src_path, &dst_path, depth + 1, err);
        } else if ft.is_file() {
            if let Err(e) = fs::copy(&src_path, &dst_path) {
                err.get_or_insert_with(|| {
                    format!("copy scratch artifact {}: {e}", src_path.display())
                });
            }
        }
    }
}

struct CandidateRunArgs<'a> {
    task: &'a Task,
    cand: &'a Candidate,
    driver: &'a TrialDriver,
    wd: &'a Path,
    dir: &'a Path,
    env: &'a BTreeMap<String, String>,
    timeout: u64,
}

async fn run_candidate_and_grade(
    args: &CandidateRunArgs<'_>,
    rec: &mut EvalRecord,
) -> Result<(bool, Option<bool>), String> {
    let (task, cand, wd, dir, env, timeout) =
        (args.task, args.cand, args.wd, args.dir, args.env, args.timeout);
    let scratch_guard = tempfile::tempdir().map_err(|e| format!("scratch tempdir: {e}"))?;
    let scratch = scratch_guard.path();
    let scratch_prompt = scratch.join("prompt.txt");
    let self_tel_file = scratch.join("self_telemetry.jsonl");
    let scratch_xdg = scratch.join("xdg_state");
    fs::create_dir_all(&scratch_xdg)
        .map_err(|e| format!("mkdir {}: {e}", scratch_xdg.display()))?;
    fs::write(&scratch_prompt, &task.prompt)
        .map_err(|e| format!("write scratch prompt.txt: {e}"))?;
    let (runner_tel_file, ex) = (dir.join("telemetry.jsonl"), task.env.exec.as_deref());
    let c_env =
        build_candidate_env(env, &cand.env, &task.prompt, scratch, &scratch_prompt, &self_tel_file);
    let started = Instant::now();
    let out = match args.driver {
        TrialDriver::Shell => {
            let c_opts = CommandEnv { cwd: Some(wd), env: Some(&c_env), env_clear: true };
            run_shell(&cand.cmd, ex, c_opts, timeout, dir, Some("candidate")).await?
        }
        TrialDriver::StoreTopology(plan) => {
            execute_store_topology(plan, wd, scratch, &c_env, &task.prompt, timeout, dir).await?
        }
    };
    rec.wall_ms = started.elapsed().as_millis() as u64;
    let (mut tel, skip, mut err) = scan_telemetry(out.stdout.as_bytes(), Some(&self_tel_file));
    let xdg_tel_file = scratch_xdg.join("impromptu/telemetry.jsonl");
    if xdg_tel_file.is_file() {
        let (xdg_tel, _, xdg_err) = scan_telemetry(b"", Some(&xdg_tel_file));
        apply_telemetry_floor(&mut tel, &xdg_tel);
        if err.is_none() {
            err = xdg_err;
        }
    }
    let (runner_tel, runner_skip, runner_err) = scan_telemetry(b"", Some(&runner_tel_file));
    tel = merge_with_runner_ledger(tel, runner_tel);
    let skip = runner_skip.or(skip);
    if let Some(re) = runner_err {
        rec.error.get_or_insert_with(|| re.clone());
        err = Some(re);
    }
    copy_scratch_artifacts(scratch, dir, 0, &mut rec.error);
    preserve_trajectory(wd, dir, &mut tel, &mut rec.error);
    let steps_only_quality = tel.quality.as_ref().is_some_and(|q| {
        q.steps.is_some()
            && q.tool_calls == 0
            && q.review_rounds == 0
            && q.turn_denied == 0
            && q.tokens_thought.is_none()
            && q.failure_category.is_none()
    });
    if tel.phases.is_none() || tel.quality.is_none() || steps_only_quality {
        let (ph, ql) =
            extract_trajectory_telemetry(&dir.join("trajectory.jsonl"), rec.wall_ms, None, None);
        tel.phases = tel.phases.or(ph);
        tel.quality = match (tel.quality.take(), ql) {
            (Some(existing), Some(mut from_traj)) if steps_only_quality => {
                from_traj.steps = existing.steps.or(from_traj.steps);
                Some(from_traj)
            }
            (existing, from_traj) => existing.or(from_traj),
        };
    }
    (rec.candidate_exit_code, rec.timed_out, rec.telemetry) = (out.exit_code, out.timed_out, tel);
    let act = rec.telemetry.tokens_in.unwrap_or(0)
        + rec.telemetry.tokens_out.unwrap_or(0)
        + rec.telemetry.turns.unwrap_or(0);
    let zmsg = out
        .exit_code
        .filter(|&c| c != 0)
        .map(|c| format!("candidate exited {c} with zero activity"));
    let early = skip.or_else(|| {
        (act == 0).then(|| err.or(zmsg)).flatten().map(|s| format!("early_failure: {s}"))
    });
    if out.timed_out {
        rec.error = Some(format!("candidate timed out after {timeout}s"));
        rec.outcome = Some(TrialOutcome::TimedOut);
        return Ok((false, None));
    }
    if let Some(e) = early {
        rec.error.get_or_insert(e);
        rec.outcome = Some(TrialOutcome::Aborted);
        return Ok((false, None));
    }
    let mut g_env = env.clone();
    g_env
        .insert("EVAL_CANDIDATE_STDOUT".into(), dir.join("candidate.stdout").display().to_string());
    let score_path = dir.join("score.json");
    let _ = fs::remove_file(&score_path);
    g_env.insert("EVAL_SCORE_FILE".into(), score_path.display().to_string());
    let traj = dir.join("trajectory.jsonl");
    if traj.is_file() {
        g_env.insert("EVAL_TRAJECTORY_FILE".into(), traj.display().to_string());
    }
    if !task.rubric.is_empty() {
        let rp = dir.join("rubric.json");
        write_json(&rp, &json!({ "task_id": task.id, "kind": task.kind, "rubric": task.rubric }))?;
        g_env.insert("EVAL_RUBRIC_FILE".into(), rp.display().to_string());
    }
    let verifier_dir = dir.join("logs/verifier");
    if task.grade_mode == GradeMode::HarborReward {
        if verifier_dir.exists() {
            fs::remove_dir_all(&verifier_dir)
                .map_err(|e| format!("reset {}: {e}", verifier_dir.display()))?;
        }
        fs::create_dir_all(&verifier_dir)
            .map_err(|e| format!("mkdir {}: {e}", verifier_dir.display()))?;
        let logs_dir = dir.join("logs").display().to_string();
        let vdir_str = verifier_dir.display().to_string();
        for (k, v) in &task.verifier_env {
            g_env.insert(k.clone(), v.clone());
        }
        let tests_dir = abs_path(&task.task_dir)?.join("tests");
        g_env.insert("TEST_DIR".into(), tests_dir.display().to_string());
        g_env.insert("LOGS_DIR".into(), logs_dir.clone());
        g_env.insert("HARBOR_LOGS_DIR".into(), logs_dir);
        g_env.insert("VERIFIER_LOGS_DIR".into(), vdir_str.clone());
        g_env.insert("HARBOR_VERIFIER_DIR".into(), vdir_str);
    }
    let grade_timeout = task.grade_timeout_secs.unwrap_or(timeout);
    let g_opts = CommandEnv { cwd: Some(wd), env: Some(&g_env), env_clear: false };
    let g = run_shell(&task.grade, ex, g_opts, grade_timeout, dir, Some("grade")).await?;
    rec.error = rec.error.take().or_else(|| g.timed_out.then(|| "grade timed out".into()));
    rec.grade_exit_code = g.exit_code;

    let mut passed_override = None;
    if task.grade_mode == GradeMode::HarborReward {
        let verdict = parse_harbor_reward(&verifier_dir, g.exit_code, g.timed_out);
        passed_override = Some(verdict.passed);
        rec.outcome = Some(verdict.outcome);
        rec.fault_domain = Some(verdict.fault_domain);
        rec.criteria = verdict.criteria;
        rec.criteria_passed = verdict.criteria_passed;
        rec.criteria_total = verdict.criteria_total;
        rec.dense_score = verdict.dense_score;
        if let Some(ve) = verdict.error {
            rec.error.get_or_insert(ve);
        }
    }
    if score_path.is_file() {
        match parse_score_file(&score_path) {
            Ok(sf) => {
                if !sf.criteria.is_empty() {
                    let (cp, ct, dense) = summarize_criteria(&sf.criteria);
                    rec.criteria = sf.criteria;
                    rec.criteria_passed = Some(cp);
                    rec.criteria_total = Some(ct);
                    rec.dense_score = dense;
                }
                if let Some(o) = sf.outcome {
                    rec.outcome = Some(o);
                }
                if let Some(fd) = sf.fault_domain {
                    rec.fault_domain = Some(fd);
                }
            }
            Err(e) => {
                rec.outcome = Some(TrialOutcome::Censored);
                rec.fault_domain = Some(FaultDomain::GraderOracle);
                rec.error.get_or_insert(e);
                passed_override = Some(false);
            }
        }
    }
    Ok((g.timed_out, passed_override))
}

async fn run_after_trial(cmd: &str, tag: &str, dir: &Path, env: &BTreeMap<String, String>) {
    let opts = CommandEnv { cwd: Some(dir), env: Some(env), env_clear: false };
    let (mut log, warn) =
        match run_shell(cmd, None, opts, AFTER_TRIAL_TIMEOUT_SECS, dir, None).await {
            Ok(o) => (
                if o.stderr.is_empty() {
                    o.stdout.clone()
                } else {
                    format!("{}\n--- stderr ---\n{}", o.stdout.trim_end_matches('\n'), o.stderr)
                },
                stage_err("after-trial-cmd", "exited with", &o),
            ),
            Err(e) => (String::new(), Some(format!("after-trial-cmd failed to run: {e}"))),
        };
    if let Some(m) = warn {
        let line = format!("[eval] warning: {m} for {tag}");
        eprintln!("{line}");
        let _ = writeln!(log, "{line}");
    }
    let _ = fs::write(dir.join("after_trial.log"), &log)
        .map_err(|e| eprintln!("[eval] warning: failed to write after_trial.log: {e}"));
}

pub(crate) async fn run_single_trial(spec: SingleTrialSpec) -> Result<EvalRecord, String> {
    let ctx = TrialCtx {
        run_id: spec.run_id,
        artifacts_root: spec.artifacts_root,
        after_trial_cmd: None,
        timeout_secs: spec.timeout_secs,
        extra_env: spec.extra_env,
        persist: PersistMode::None,
    };
    let meta = TrialMeta {
        task_hash: spec.task_hash,
        split: spec.split,
        model_id: spec.model_id,
        protocol_id: spec.protocol_id,
        protocol_spec_hash: spec.protocol_spec_hash,
        resolved_digest: spec.resolved_digest,
    };
    run_trial_with_driver(&ctx, &spec.task, &spec.candidate, spec.trial, &spec.driver, meta).await
}

async fn run_trial(
    ctx: &TrialCtx,
    task: &Task,
    cand: &Candidate,
    trial: u32,
) -> Result<EvalRecord, String> {
    run_trial_with_driver(ctx, task, cand, trial, &TrialDriver::Shell, TrialMeta::default()).await
}

fn abs_path(p: &Path) -> Result<PathBuf, String> {
    std::path::absolute(p).map_err(|e| format!("resolve {}: {e}", p.display()))
}

async fn run_trial_with_driver(
    ctx: &TrialCtx,
    task: &Task,
    cand: &Candidate,
    trial: u32,
    driver: &TrialDriver,
    meta: TrialMeta,
) -> Result<EvalRecord, String> {
    let wd_guard = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
    let wd = wd_guard.path();
    let rec_dir = ctx.artifacts_root.join(&task.id).join(format!("{}_t{trial}", cand.id));
    // Stages run with `cwd = wd`, so every path handed to them must be absolute.
    let (dir, task_dir) = (abs_path(&rec_dir)?, abs_path(&task.task_dir)?);
    fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    fs::write(dir.join("prompt.txt"), &task.prompt)
        .map_err(|e| format!("write prompt.txt: {e}"))?;
    let timeout = ctx.timeout_secs.or(task.timeout_secs).unwrap_or(DEFAULT_TIMEOUT_SECS);
    let (mut env, dirs) = (ctx.extra_env.clone(), dir.display().to_string());
    for (k, v) in &task.env_vars {
        if !is_runner_only_eval_env_key(k) {
            env.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    for (k, v) in [
        ("EVAL_RUN_ID", ctx.run_id.as_str()),
        ("EVAL_WORKDIR", &wd.display().to_string()),
        ("EVAL_TASK_DIR", &task_dir.display().to_string()),
        ("EVAL_TASK_ID", &task.id),
        ("EVAL_TASK_KIND", task.kind.as_str()),
        ("EVAL_CANDIDATE_ID", &cand.id),
        ("EVAL_TRIAL", &trial.to_string()),
        ("EVAL_ARTIFACT_DIR", &dirs),
        ("EVAL_TIMEOUT_SECS", &timeout.to_string()),
    ] {
        env.insert(k.into(), v.into());
    }
    let mut rec = EvalRecord {
        run_id: ctx.run_id.clone(),
        task_id: task.id.clone(),
        kind: task.kind.clone(),
        candidate_id: cand.id.clone(),
        trial,
        setup_ok: true,
        artifact_dir: rec_dir.display().to_string(),
        task_hash: meta.task_hash.or_else(|| task.task_hash.clone()),
        split: meta.split.or(task.split),
        model_id: meta.model_id,
        protocol_id: meta.protocol_id,
        protocol_spec_hash: meta.protocol_spec_hash,
        resolved_digest: meta.resolved_digest,
        ..Default::default()
    };
    if let Some(cmd) = task.env.setup.as_deref() {
        let s_opts = CommandEnv { cwd: Some(wd), env: Some(&env), env_clear: false };
        let o = run_shell(cmd, None, s_opts, timeout, &dir, Some("setup")).await?;
        rec.error = stage_err("env.setup", "failed with exit", &o);
        rec.setup_ok = rec.error.is_none();
        if !rec.setup_ok {
            rec.outcome = Some(TrialOutcome::Censored);
            rec.fault_domain = Some(FaultDomain::EnvironmentInfra);
        }
    }
    let (grade_timed_out, passed_override) = if rec.setup_ok {
        let cargs = CandidateRunArgs { task, cand, driver, wd, dir: &dir, env: &env, timeout };
        run_candidate_and_grade(&cargs, &mut rec).await?
    } else {
        (false, None)
    };
    if let Some(cmd) = task.env.teardown.as_deref() {
        let t_opts = CommandEnv { cwd: Some(wd), env: Some(&env), env_clear: false };
        let r = run_shell(cmd, None, t_opts, TEARDOWN_TIMEOUT_SECS, &dir, Some("teardown")).await;
        if rec.error.is_none() {
            rec.error = r.map_or_else(
                |e| Some(format!("env.teardown error: {e}")),
                |o| {
                    (!o.timed_out)
                        .then(|| stage_err("env.teardown", "failed with exit", &o))
                        .flatten()
                },
            );
        }
    }
    rec.passed = rec.setup_ok
        && !rec.timed_out
        && !grade_timed_out
        && passed_override.unwrap_or(rec.grade_exit_code == Some(0));
    if rec.outcome.is_none() {
        rec.outcome = Some(if rec.passed {
            TrialOutcome::Passed
        } else if grade_timed_out {
            rec.fault_domain.get_or_insert(FaultDomain::GraderOracle);
            TrialOutcome::Censored
        } else {
            TrialOutcome::Failed
        });
    }
    let mut snap = serde_json::to_value(&task.fm).map_err(|e| e.to_string())?;
    snap["prompt"] = json!(task.prompt);
    for (name, val) in [
        ("task.json", snap),
        ("candidate.json", json!(cand)),
        ("telemetry.json", json!(&rec.telemetry)),
        ("metrics.json", json!(rec)),
    ] {
        write_json(&dir.join(name), &val)?;
    }
    if let Some(cmd) = ctx.after_trial_cmd.as_deref() {
        env.insert("EVAL_PASSED".into(), rec.passed.to_string());
        run_after_trial(cmd, &format!("{}/{}_t{trial}", task.id, cand.id), &dir, &env).await;
    }
    Ok(rec)
}

async fn execute_matrix(
    tasks: Vec<Task>,
    candidates: Vec<Candidate>,
    trials: u32,
    jobs: usize,
    skip_set: HashSet<(String, String, u32)>,
    ctx: TrialCtx,
) -> Result<Vec<EvalRecord>, String> {
    let (sem, ctx, mut set) =
        (Arc::new(Semaphore::new(jobs.max(1))), Arc::new(ctx), JoinSet::new());
    for task in &tasks {
        for cand in &candidates {
            for trial in (1..=trials.max(1))
                .filter(|t| !skip_set.contains(&(task.id.clone(), cand.id.clone(), *t)))
            {
                let (sem, ctx, task, cand) = (sem.clone(), ctx.clone(), task.clone(), cand.clone());
                set.spawn(async move {
                    let _p = sem.acquire_owned().await.map_err(|e| e.to_string())?;
                    let rec = run_trial(&ctx, &task, &cand, trial).await?;
                    match &ctx.persist {
                        PersistMode::None => {}
                        PersistMode::Jsonl(lock) => {
                            let s = serde_json::to_string(&rec).map_err(|e| e.to_string())?;
                            writeln!(*lock.lock().await, "{s}")
                                .map_err(|e| format!("write results: {e}"))?;
                        }
                        PersistMode::Grid(grid_dir, hashes) => {
                            let mut cell =
                                GridCell::from_eval_record(&rec, Utc::now().to_rfc3339());
                            cell.spec_hash = hashes.get(&rec.candidate_id).cloned();
                            write_grid_cell(grid_dir, &cell)?;
                        }
                    }
                    Ok::<EvalRecord, String>(rec)
                });
            }
        }
    }
    let mut written = Vec::new();
    while let Some(res) = set.join_next().await {
        written.push(res.map_err(|e| format!("trial task panicked: {e}"))??);
    }
    written.sort_by(|a, b| {
        (&a.task_id, &a.candidate_id, a.trial).cmp(&(&b.task_id, &b.candidate_id, b.trial))
    });
    Ok(written)
}

pub async fn run_eval(cfg: &RunConfig) -> Result<Vec<EvalRecord>, String> {
    let q = TaskQuery {
        filter: cfg.filter.as_deref(),
        task_ids: &cfg.task_ids,
        tags: &cfg.tags,
        kind: cfg.kind.as_ref(),
    };
    let (tasks, run_id) =
        (load_tasks_filtered(&cfg.tasks_dir, &q)?, Utc::now().format("%Y%m%dT%H%M%SZ").to_string());
    let mut skip_set = HashSet::new();
    if cfg.resume && cfg.out_path.exists() {
        skip_set.extend(
            read_records(&cfg.out_path)?.into_iter().map(|r| (r.task_id, r.candidate_id, r.trial)),
        );
    }
    let parent =
        cfg.out_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    let out = OpenOptions::new()
        .create(true)
        .write(true)
        .append(cfg.resume)
        .truncate(!cfg.resume)
        .open(&cfg.out_path)
        .map_err(|e| format!("open {}: {e}", cfg.out_path.display()))?;
    let stem = cfg.out_path.file_stem().and_then(|s| s.to_str()).unwrap_or("results");
    let ctx = TrialCtx {
        artifacts_root: parent.join(format!("{stem}_artifacts")).join(&run_id),
        run_id,
        after_trial_cmd: cfg.after_trial_cmd.clone(),
        timeout_secs: cfg.timeout_secs,
        extra_env: BTreeMap::new(),
        persist: PersistMode::Jsonl(Arc::new(Mutex::new(out))),
    };
    execute_matrix(tasks, cfg.candidates.clone(), cfg.trials, cfg.jobs, skip_set, ctx).await
}

pub async fn run_eval_grid(cfg: &GridRunConfig) -> Result<Vec<EvalRecord>, String> {
    run_eval_grid_with_env(cfg, &BTreeMap::new()).await
}

pub async fn run_eval_grid_with_env(
    cfg: &GridRunConfig,
    extra_env: &BTreeMap<String, String>,
) -> Result<Vec<EvalRecord>, String> {
    if cfg.candidates.is_empty() {
        return Err("at least one candidate must be provided".into());
    }
    let q = TaskQuery {
        filter: cfg.filter.as_deref(),
        task_ids: &cfg.task_ids,
        tags: &cfg.tags,
        kind: cfg.kind.as_ref(),
    };
    let (tasks, run_id) =
        (load_tasks_filtered(&cfg.tasks_dir, &q)?, Utc::now().format("%Y%m%dT%H%M%SZ").to_string());
    let (candidates, spec_hashes, skip_set) = prepare_grid_run(cfg, &tasks)?;
    let ctx = TrialCtx {
        run_id,
        artifacts_root: cfg.grid_dir.join("artifacts"),
        after_trial_cmd: cfg.after_trial_cmd.clone(),
        timeout_secs: cfg.timeout_secs,
        extra_env: extra_env.clone(),
        persist: PersistMode::Grid(cfg.grid_dir.clone(), Arc::new(spec_hashes)),
    };
    execute_matrix(tasks, candidates, cfg.trials, cfg.jobs, skip_set, ctx).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_telemetry_extracts_and_deduplicates() {
        assert_eq!(scan_telemetry(b"hello world\nnot json\n", None).0, TelemetrySummary::default());
        let jsonl = concat!(
            "plain log prefix\n",
            r#"{"tokens_in":100,"tokens_cached":40,"tokens_out":20,"cost_usd":0.002,"turns":1}"#,
            "\n",
            r#"{"tokens_in":50,"tokens_cached":10,"tokens_out":10,"cost_usd":0.001,"tape_path":"/tmp/tape.jsonl"}"#,
            "\n",
        );
        let p = scan_telemetry(jsonl.as_bytes(), None).0;
        assert_eq!(
            (
                p.tokens_in,
                p.tokens_cached,
                p.tokens_out,
                p.cost_usd,
                p.turns,
                p.tape_path.as_deref()
            ),
            (Some(150), Some(50), Some(30), Some(0.003), Some(1), Some("/tmp/tape.jsonl"))
        );

        let eval_pref = concat!(
            r#"{"tokens_in":18013706,"tokens_cached":17647378,"tokens_out":12860,"cost_usd":0.42,"tape_path":"/tmp/ephemeral/tape.jsonl"}"#,
            "\n",
            r#"{"event":"eval.telemetry","runner":"runner","mode":"oneshot","ok":true,"tokens_in":18013706,"tokens_cached":17647378,"tokens_out":12860,"cost_usd":0.42,"turns":3,"tape_path":"/tmp/workdir/.eval_runner_tape.jsonl"}"#,
            "\n",
        );
        let pe = scan_telemetry(eval_pref.as_bytes(), None).0;
        assert_eq!(
            (
                pe.tokens_in,
                pe.tokens_cached,
                pe.tokens_out,
                pe.cost_usd,
                pe.turns,
                pe.tape_path.as_deref(),
                pe.trajectory_path.as_deref()
            ),
            (
                Some(18_013_706),
                Some(17_647_378),
                Some(12_860),
                Some(0.42),
                Some(3),
                Some("/tmp/workdir/.eval_runner_tape.jsonl"),
                Some("/tmp/workdir/.eval_runner_tape.jsonl")
            )
        );

        let traj_pref = concat!(
            r#"{"ok":true,"tokens_in":100,"tokens_out":20,"tape_path":"/tmp/old_tape.jsonl"}"#,
            "\n",
            r#"{"event":"eval.telemetry","trajectory_path":"/tmp/workdir/trajectory.jsonl","turns":2}"#,
            "\n",
        );
        let pt = scan_telemetry(traj_pref.as_bytes(), None).0;
        assert_eq!(
            (
                pt.tokens_in,
                pt.tokens_out,
                pt.turns,
                pt.trajectory_path.as_deref(),
                pt.tape_path.as_deref()
            ),
            (
                Some(100),
                Some(20),
                Some(2),
                Some("/tmp/workdir/trajectory.jsonl"),
                Some("/tmp/workdir/trajectory.jsonl")
            )
        );

        let tmp = tempfile::tempdir().unwrap();
        let sidecar = tmp.path().join("telemetry.jsonl");
        let stdout = concat!(
            r#"{"tokens_in":500,"tokens_cached":300,"tokens_out":40,"cost_usd":0.01}"#,
            "\n",
            r#"{"tokens_in":700,"tokens_cached":500,"tokens_out":60,"cost_usd":0.02}"#,
            "\n",
            r#"{"event":"eval.telemetry","tokens_in":1200,"tokens_cached":800,"tokens_out":100,"cost_usd":0.03,"turns":2}"#,
            "\n",
        );
        fs::write(&sidecar, concat!(
            r#"{"tokens_in":500,"tokens_cached":300,"tokens_out":40,"cost_usd":0.01}"#, "\n",
            r#"{"event":"eval.telemetry","tokens_in":1200,"tokens_cached":800,"tokens_out":100,"cost_usd":0.03,"turns":2,"tape_path":"/tmp/sidecar_tape.jsonl"}"#, "\n",
        )).unwrap();
        let ps = scan_telemetry(stdout.as_bytes(), Some(&sidecar)).0;
        assert_eq!(
            (
                ps.tokens_in,
                ps.tokens_cached,
                ps.tokens_out,
                ps.cost_usd,
                ps.turns,
                ps.tape_path.as_deref()
            ),
            (
                Some(1200),
                Some(800),
                Some(100),
                Some(0.03),
                Some(2),
                Some("/tmp/sidecar_tape.jsonl")
            )
        );

        let zero_eval = concat!(
            r#"{"tokens_in":300,"tokens_cached":100,"tokens_out":25,"cost_usd":0.01}"#,
            "\n",
            r#"{"event":"eval.telemetry","ok":true,"tokens_in":0,"tokens_out":0}"#,
            "\n",
        );
        let pz = scan_telemetry(zero_eval.as_bytes(), None).0;
        assert_eq!(
            (pz.tokens_in, pz.tokens_cached, pz.tokens_out),
            (Some(300), Some(100), Some(25))
        );

        let partial = concat!(
            r#"{"event":"eval.telemetry","tokens_in":1200,"tokens_cached":300,"tokens_out":250,"cost_usd":0.18,"turns":4}"#,
            "\n",
            r#"{"event":"eval.telemetry","tokens_out":290,"turns":5}"#,
            "\n",
        );
        let pp = scan_telemetry(partial.as_bytes(), None).0;
        assert_eq!(
            (pp.tokens_in, pp.tokens_cached, pp.tokens_out, pp.turns),
            (Some(1200), Some(300), Some(290), Some(5))
        );
        assert!((pp.cost_usd.unwrap() - 0.18).abs() < 1e-9);
    }

    #[test]
    fn scan_telemetry_distinguishes_missing_from_unreadable_sidecar() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing.jsonl");
        assert_eq!(scan_telemetry(b"", Some(&missing)), (TelemetrySummary::default(), None, None));

        let bad_utf8 = tmp.path().join("corrupt.jsonl");
        fs::write(&bad_utf8, [0xff, 0xfe, 0x00]).unwrap();
        let (tel, skip, err) = scan_telemetry(b"", Some(&bad_utf8));
        assert_eq!(tel, TelemetrySummary::default());
        assert!(skip.is_none());
        let msg = err.expect("invalid UTF-8 telemetry sidecar must surface an error");
        assert!(msg.contains("read telemetry sidecar"), "unexpected error: {msg}");

        let (_, _, dir_err) = scan_telemetry(b"", Some(tmp.path()));
        assert!(dir_err.is_some(), "non-file telemetry sidecar must surface an error");
    }

    #[test]
    fn scan_telemetry_blocks_spoofed_lowering_and_preserves_runner_ledger() {
        // Non-zero lower, zero, and negative `eval.telemetry` lines must never overwrite summed
        // plain rows or earlier `eval.telemetry` totals.
        let spoofed = concat!(
            r#"{"tokens_in":600,"tokens_cached":100,"tokens_out":120,"cost_usd":0.20,"turns":2}"#,
            "\n",
            r#"{"tokens_in":600,"tokens_cached":100,"tokens_out":120,"cost_usd":0.20,"turns":2}"#,
            "\n",
            r#"{"event":"eval.telemetry","tokens_in":1500,"tokens_cached":250,"tokens_out":300,"cost_usd":0.50,"turns":4}"#,
            "\n",
            r#"{"event":"eval.telemetry","tokens_in":1,"tokens_cached":0,"tokens_out":1,"cost_usd":0.0001,"turns":1}"#,
            "\n",
            r#"{"event":"eval.telemetry","tokens_in":0,"tokens_cached":0,"tokens_out":0,"cost_usd":0.0,"turns":0}"#,
            "\n",
            r#"{"tokens_in":0,"cost_usd":-10.0}"#,
            "\n",
        );
        let tel = scan_telemetry(spoofed.as_bytes(), None).0;
        assert_eq!(
            (tel.tokens_in, tel.tokens_cached, tel.tokens_out, tel.turns, tel.metering_source),
            (Some(1500), Some(250), Some(300), Some(4), Some(MeteringSource::SelfReported))
        );
        assert!((tel.cost_usd.unwrap() - 0.50).abs() < 1e-9);

        // Two legitimately identical plain rows in the same stream are summed (not dropped), while
        // a lower non-zero `eval.telemetry` line cannot override their sum.
        let dup_plain = concat!(
            r#"{"tokens_in":400,"tokens_out":50,"cost_usd":0.10}"#,
            "\n",
            r#"{"tokens_in":400,"tokens_out":50,"cost_usd":0.10}"#,
            "\n",
            r#"{"event":"eval.telemetry","tokens_in":1,"tokens_out":1,"cost_usd":0.0001}"#,
            "\n",
        );
        let dp = scan_telemetry(dup_plain.as_bytes(), None).0;
        assert_eq!((dp.tokens_in, dp.tokens_out), (Some(800), Some(100)));
        assert!((dp.cost_usd.unwrap() - 0.20).abs() < 1e-9);

        // Authoritative runner ledger wins strictly (candidate can neither lower, zero, nor inflate).
        let runner = TelemetrySummary {
            tokens_in: Some(900),
            tokens_cached: Some(150),
            tokens_out: Some(110),
            cost_usd: None,
            turns: Some(3),
            ..Default::default()
        };
        let merged = merge_with_runner_ledger(tel, runner);
        assert_eq!(
            (
                merged.tokens_in,
                merged.tokens_cached,
                merged.tokens_out,
                merged.cost_usd,
                merged.turns,
                merged.metering_source,
            ),
            (Some(900), Some(150), Some(110), None, Some(3), Some(MeteringSource::RuntimeLedger))
        );
    }
}
