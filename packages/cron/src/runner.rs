//! Background digest flusher, Store trigger watcher, and dynamic per-trigger scheduler tasks.

use crate::contract::EVENT_CRON_FIRE;
use crate::presence::{effective_interval_secs, DEFAULT_STALE_PRESENCE_MS};
use crate::schedule::{resolve_tz, CronExpr};
use crate::trigger::{is_cron_trigger_store_event, CronTriggerNode, TriggerScopeKey};
use crate::{
    epoch_now_ms, CronRuntime, CronSlotLease, CronTickPayload, RouteOutcome, EXTRA_STORE_EMITTED,
};
use impromptu_core::plugin::PluginEmitter;
use impromptu_core::state::{redact_uri_passwords_in_text, StoreBackendExt, StoreProfile};
use impromptu_core::Event;
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use process_wrap::std::{ChildWrapper, CommandWrap};
use std::collections::HashMap;
use std::io;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::ChildStdout as TokioChildStdout;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

const STORE_RECONCILE_POLL_MS: u64 = 1000;
const LEASE_RELEASE_TIMEOUT_MS: u64 = 500;

#[derive(Debug)]
enum CommandRunOutcome {
    Exited { code: i32, stdout: Vec<u8> },
    TimedOut,
    Cancelled,
}

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    if let Ok(raw) = i32::try_from(pid) {
        if raw > 1 {
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(raw),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
    }
}

struct ScopedProcessGroup {
    child: Option<Box<dyn ChildWrapper>>,
    pid: u32,
    kill_on_drop: bool,
}

impl ScopedProcessGroup {
    fn spawn(cmd: Command) -> io::Result<Self> {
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
        Ok(Self {
            child: Some(child),
            pid,
            kill_on_drop: true,
        })
    }

    fn take_stdout(&mut self) -> io::Result<Option<TokioChildStdout>> {
        let out = self
            .child
            .as_mut()
            .and_then(|c| c.inner_mut().stdout().take());
        out.map(TokioChildStdout::from_std).transpose()
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self.child.as_mut() {
            Some(c) => c.try_wait(),
            None => Ok(None),
        }
    }

    fn kill_group(&mut self) {
        if let Some(c) = self.child.as_mut() {
            if c.kill().is_err() {
                let _ = c.try_wait();
            }
        }
        #[cfg(unix)]
        kill_process_group(self.pid);
        self.kill_on_drop = false;
    }

    async fn kill_and_reap(mut self) {
        self.kill_group();
        if let Some(mut c) = self.child.take() {
            let _ = tokio::task::spawn_blocking(move || c.wait()).await;
        }
    }
}

impl Drop for ScopedProcessGroup {
    fn drop(&mut self) {
        if self.kill_on_drop {
            self.kill_group();
        }
    }
}

/// Runs `cmd` inside its own `process_wrap` process group (zero `unsafe`), enforcing `timeout`
/// and `cancel`, and killing the full process group on timeout, cancellation, or exit.
async fn run_command_pgid(
    mut cmd: Command,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> io::Result<CommandRunOutcome> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut group = ScopedProcessGroup::spawn(cmd)?;
    let stdout_pipe = group.take_stdout()?;
    let out_task = tokio::spawn(async move {
        let Some(mut r) = stdout_pipe else {
            return Vec::new();
        };
        let mut buf = Vec::new();
        let _ = r.read_to_end(&mut buf).await;
        buf
    });

    let deadline = tokio::time::Instant::now() + timeout;
    let exit_code = loop {
        match group.try_wait() {
            Ok(Some(st)) => break st.code().unwrap_or(1),
            Ok(None) => {}
            Err(e) => {
                out_task.abort();
                group.kill_and_reap().await;
                return Err(e);
            }
        }
        let cancelled = async {
            match cancel {
                Some(tok) => tok.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            biased;
            _ = cancelled => {
                out_task.abort();
                group.kill_and_reap().await;
                return Ok(CommandRunOutcome::Cancelled);
            }
            _ = tokio::time::sleep_until(deadline) => {
                out_task.abort();
                group.kill_and_reap().await;
                return Ok(CommandRunOutcome::TimedOut);
            }
            _ = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
    };

    // Reap any detached grandchildren remaining in this PGID after the leader exits.
    group.kill_group();
    let out_abort = out_task.abort_handle();
    let stdout = match tokio::time::timeout(Duration::from_millis(500), out_task).await {
        Ok(res) => res.unwrap_or_default(),
        Err(_) => {
            out_abort.abort();
            Vec::new()
        }
    };
    Ok(CommandRunOutcome::Exited {
        code: exit_code,
        stdout,
    })
}

fn fire_event(payload: CronTickPayload) -> Event {
    Event::new(
        EVENT_CRON_FIRE,
        serde_json::to_value(payload).unwrap_or_default(),
    )
}

async fn execute_job_text(
    node: &CronTriggerNode,
    profile: StoreProfile,
    secs: u64,
    stop: &CancellationToken,
) -> Option<String> {
    let j = &node.job;
    let mut out = String::new();
    if let Some(cmd) = j.cmd.as_deref() {
        if stop.is_cancelled() {
            return None;
        }
        if !profile.is_personal() {
            eprintln!(
                "[cron] warning: suppressing cmd-bearing trigger '{}:{}' on non-personal store",
                node.tenant_id, node.name
            );
            return None;
        }
        let mut c = Command::new("bash");
        c.args(["-c", cmd]);
        if let Ok(CommandRunOutcome::Exited { code: 0, stdout }) =
            run_command_pgid(c, Duration::from_secs(secs.max(1)), Some(stop)).await
        {
            out = String::from_utf8_lossy(&stdout).into_owned();
        }
    }
    Some(match (j.prompt.as_deref(), out.trim()) {
        (p, "") => p.unwrap_or("").into(),
        (None | Some(""), o) => o.into(),
        (Some(p), o) => format!("{p}\n{o}"),
    })
}

async fn release_lease_best_effort(rt: &Arc<CronRuntime>, lease: CronSlotLease) {
    let rt_rel = Arc::clone(rt);
    let task = tokio::task::spawn_blocking(move || rt_rel.release_slot_lease(&lease));
    // Detach the blocking release if the Store stalls; the lease TTL remains the backstop.
    let _ = tokio::time::timeout(Duration::from_millis(LEASE_RELEASE_TIMEOUT_MS), task).await;
}

async fn fire_trigger_once(
    rt: &Arc<CronRuntime>,
    node: &CronTriggerNode,
    slot_ms: u64,
    emitter: &PluginEmitter,
    secs: u64,
    stop: &CancellationToken,
) -> bool {
    if stop.is_cancelled() {
        return false;
    }
    let rt_probe = Arc::clone(rt);
    let probe = tokio::task::spawn_blocking(move || rt_probe.resolve_primary_fire_gate());
    let (profile, client_only, external) = tokio::select! {
        biased;
        _ = stop.cancelled() => return false,
        res = probe => res.unwrap_or((StoreProfile::Shared, true, true)),
    };
    if stop.is_cancelled() {
        return false;
    }
    if client_only {
        return true;
    }
    if node.job.cmd.is_some() && !profile.is_personal() {
        eprintln!(
            "[cron] warning: suppressing cmd-bearing trigger '{}:{}' on non-personal store",
            node.tenant_id, node.name
        );
        return true;
    }

    if node.job.emit_to_store && !external {
        eprintln!(
            "[cron] warning: skipping emit_to_store trigger '{}:{}' because no Store is attached",
            node.tenant_id, node.name
        );
        return true;
    }

    let held_lease = if external && (!profile.is_personal() || node.job.emit_to_store) {
        let rt_claim = Arc::clone(rt);
        let trigger_id = node.id.clone();
        let stop_after = stop.clone();
        let claim_task = tokio::task::spawn_blocking(move || {
            let res = rt_claim.claim_slot_lease(&trigger_id, slot_ms);
            if stop_after.is_cancelled() {
                if let Ok(Some(ref held)) = res {
                    let _ = rt_claim.release_slot_lease(held);
                }
                return Ok(None);
            }
            res
        });
        tokio::select! {
            biased;
            _ = stop.cancelled() => return false,
            res = claim_task => match res {
                Ok(Ok(Some(lease))) => Some(lease),
                Ok(Ok(None)) => return true,
                Ok(Err(err)) => {
                    eprintln!(
                        "[cron] warning: failed to claim slot lease for '{}:{}': {}",
                        node.tenant_id,
                        node.name,
                        redact_uri_passwords_in_text(&err)
                    );
                    return true;
                }
                Err(_) => return true,
            },
        }
    } else {
        None
    };

    let text = tokio::select! {
        biased;
        _ = stop.cancelled() => {
            if let Some(lease) = held_lease {
                release_lease_best_effort(rt, lease).await;
            }
            return false;
        }
        t = execute_job_text(node, profile, secs, stop) => t,
    };
    if stop.is_cancelled() {
        if let Some(lease) = held_lease {
            release_lease_best_effort(rt, lease).await;
        }
        return false;
    }
    let Some(text) = text else {
        if let Some(lease) = held_lease {
            release_lease_best_effort(rt, lease).await;
        }
        return true;
    };

    if let Some(lease) = held_lease {
        let rt_done = Arc::clone(rt);
        let stop_done = stop.clone();
        let lease_for_done = lease.clone();
        let tick_for_done = node
            .job
            .emit_to_store
            .then(|| (node.clone(), text.clone()));
        let done_task = tokio::task::spawn_blocking(move || {
            if stop_done.is_cancelled() {
                let _ = rt_done.release_slot_lease(&lease_for_done);
                return Ok(false);
            }
            match tick_for_done {
                Some((ref n, ref t)) => {
                    rt_done.complete_slot_lease_with_tick(&lease_for_done, n, t)
                }
                None => rt_done.complete_slot_lease(&lease_for_done),
            }
        });
        let completed = tokio::select! {
            biased;
            _ = stop.cancelled() => {
                release_lease_best_effort(rt, lease).await;
                return false;
            }
            res = done_task => match res {
                Ok(Ok(ok)) => ok,
                Ok(Err(err)) => {
                    eprintln!(
                        "[cron] warning: failed to complete slot lease for '{}:{}': {}",
                        node.tenant_id,
                        node.name,
                        redact_uri_passwords_in_text(&err)
                    );
                    false
                }
                Err(_) => false,
            },
        };
        if stop.is_cancelled() {
            return false;
        }
        if !completed {
            return true;
        }
    }

    if let RouteOutcome::Emit(mut payload) =
        rt.route_output(node, &text, None, epoch_now_ms(), None)
    {
        if node.job.emit_to_store {
            payload
                .extra
                .insert(EXTRA_STORE_EMITTED.into(), serde_json::Value::Bool(true));
        }
        if !stop.is_cancelled() {
            let _ = emitter.emit(fire_event(payload).into()).await;
        }
    }
    true
}

async fn run_digest_flusher(rt: Arc<CronRuntime>, emitter: PluginEmitter, stop: CancellationToken) {
    let mut direct_rx = rt
        .direct_rx
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    loop {
        if stop.is_cancelled() {
            break;
        }
        let now_ms = epoch_now_ms();
        for payload in rt.flush_due_digests(now_ms) {
            if stop.is_cancelled() {
                return;
            }
            let _ = emitter.emit(fire_event(payload).into()).await;
        }
        if let Some(rx) = direct_rx.as_mut() {
            while let Ok(payload) = rx.try_recv() {
                if !stop.is_cancelled() {
                    let _ = emitter.emit(fire_event(payload).into()).await;
                }
            }
        }
        match (rt.next_digest_deadline_ms(), direct_rx.as_mut()) {
            (Some(deadline_ms), Some(rx)) => {
                let wait_ms = deadline_ms.saturating_sub(epoch_now_ms()).max(1);
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = rt.digest_notify.notified() => {},
                    Some(p) = rx.recv() => {
                        if !stop.is_cancelled() {
                            let _ = emitter.emit(fire_event(p).into()).await;
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {},
                }
            }
            (Some(deadline_ms), None) => {
                let wait_ms = deadline_ms.saturating_sub(epoch_now_ms()).max(1);
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = rt.digest_notify.notified() => {},
                    _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {},
                }
            }
            (None, Some(rx)) => {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = rt.digest_notify.notified() => {},
                    Some(p) = rx.recv() => {
                        if !stop.is_cancelled() {
                            let _ = emitter.emit(fire_event(p).into()).await;
                        }
                    }
                }
            }
            (None, None) => {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = rt.digest_notify.notified() => {},
                }
            }
        }
    }
}

async fn run_store_watcher(rt: Arc<CronRuntime>, stop: CancellationToken) {
    loop {
        if stop.is_cancelled() {
            break;
        }
        let store_notif = rt.store_notify.notified();
        tokio::pin!(store_notif);
        store_notif.as_mut().enable();
        let store_opt = rt.current_store();
        let Some(store) = store_opt else {
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = &mut store_notif => {},
            }
            continue;
        };
        let rt_init = Arc::clone(&rt);
        let store_init = Arc::clone(&store);
        let init_task = tokio::task::spawn_blocking(move || {
            rt_init.ensure_primary_initialized()?;
            let seq = store_init.head_seq().unwrap_or(0);
            let _ = rt_init.sync_from_store();
            Ok::<u64, String>(seq)
        });
        let init_res = tokio::select! {
            biased;
            _ = stop.cancelled() => return,
            res = init_task => res,
        };
        let mut last_seq = match init_res {
            Ok(Ok(seq)) => seq,
            Ok(Err(_)) | Err(_) => {
                // Avoid busy-looping while deferred init is waiting for host attach or latched failed.
                tokio::select! {
                    _ = stop.cancelled() => return,
                    _ = &mut store_notif => {},
                    _ = tokio::time::sleep(Duration::from_millis(STORE_RECONCILE_POLL_MS)) => {},
                }
                continue;
            }
        };
        let mut sub = Some(store.subscribe_all());
        loop {
            if stop.is_cancelled() {
                return;
            }
            enum WatchWake {
                Reattach,
                SubClosed,
                Poll,
            }
            let wake = {
                let store_notif = rt.store_notify.notified();
                tokio::pin!(store_notif);
                store_notif.as_mut().enable();
                if let Some(ref mut s) = sub {
                    tokio::select! {
                        _ = stop.cancelled() => return,
                        _ = &mut store_notif => WatchWake::Reattach,
                        notif = s.recv() => {
                            if notif.is_none() { WatchWake::SubClosed } else { WatchWake::Poll }
                        }
                        _ = tokio::time::sleep(Duration::from_millis(STORE_RECONCILE_POLL_MS)) => WatchWake::Poll,
                    }
                } else {
                    tokio::select! {
                        _ = stop.cancelled() => return,
                        _ = &mut store_notif => WatchWake::Reattach,
                        _ = tokio::time::sleep(Duration::from_millis(STORE_RECONCILE_POLL_MS)) => WatchWake::Poll,
                    }
                }
            };
            match wake {
                WatchWake::Reattach => break,
                WatchWake::SubClosed => {
                    // `BridgeStoreBackend::subscribe_all` yields a closed receiver immediately;
                    // drop it and fall back to bounded polling instead of busy-looping.
                    sub = None;
                    continue;
                }
                WatchWake::Poll => {}
            }
            let rt_poll = Arc::clone(&rt);
            let store_poll = Arc::clone(&store);
            let poll_task = tokio::task::spawn_blocking(move || {
                if rt_poll.ensure_primary_initialized().is_err() {
                    return last_seq;
                }
                let head = store_poll.head_seq().unwrap_or(last_seq);
                if head > last_seq {
                    let should_sync = if head.saturating_sub(last_seq) > 256 {
                        true
                    } else {
                        store_poll
                            .events_since(last_seq, Some(256))
                            .map(|evs| {
                                evs.len() >= 256 || evs.iter().any(is_cron_trigger_store_event)
                            })
                            .unwrap_or(true)
                    };
                    if should_sync {
                        let _ = rt_poll.sync_from_store();
                    }
                    head
                } else {
                    last_seq
                }
            });
            last_seq = tokio::select! {
                biased;
                _ = stop.cancelled() => return,
                res = poll_task => res.unwrap_or(last_seq),
            };
        }
    }
}

async fn run_single_trigger_task(
    rt_j: Arc<CronRuntime>,
    node: CronTriggerNode,
    emitter: PluginEmitter,
    stop: CancellationToken,
) {
    let j = &node.job;
    let secs = rt_j.timeout_secs;
    let mut n = 0u64;
    let mut last_fire_ms = epoch_now_ms();
    let tz = match resolve_tz(j.tz.as_deref()) {
        Ok(tz) => tz,
        Err(err) => {
            eprintln!(
                "[cron] warning: skipping trigger '{}:{}': {err}",
                node.tenant_id, node.name
            );
            return;
        }
    };
    let quiet_hours = match j.quiet_hours.as_ref().map(|q| q.parse()).transpose() {
        Ok(qh) => qh,
        Err(err) => {
            eprintln!(
                "[cron] warning: skipping trigger '{}:{}': {err}",
                node.tenant_id, node.name
            );
            return;
        }
    };
    let effective_quiet = if j.urgent { None } else { quiet_hours.as_ref() };
    let cron_expr = j.cron.as_deref().and_then(|s| CronExpr::parse(s).ok());
    if let Some(expr) = cron_expr {
        loop {
            let now_secs = (epoch_now_ms() / 1000) as i64;
            let Some(next_secs) = expr.next_fire_after_in_tz(now_secs, tz, effective_quiet) else {
                break;
            };
            let delay_secs = (next_secs - now_secs).max(1) as u64;
            let woke = tokio::select! {
                _ = stop.cancelled() => false,
                _ = tokio::time::sleep(Duration::from_secs(delay_secs)) => true,
            };
            if !woke {
                break;
            }
            let now_ms = epoch_now_ms();
            let woke_secs = (now_ms / 1000) as i64;
            if woke_secs < next_secs
                || effective_quiet.is_some_and(|q| q.contains_epoch_secs(woke_secs, tz))
            {
                continue;
            }
            if j.presence_aware && !j.urgent {
                let cron_base_secs = expr
                    .next_fire_after_in_tz(next_secs, tz, effective_quiet)
                    .map(|after| (after - next_secs).max(1) as u64)
                    .unwrap_or(delay_secs);
                let pstate = rt_j.presence_state();
                let backoff_ms = effective_interval_secs(cron_base_secs, j, &pstate, now_ms)
                    .saturating_mul(1000);
                let stale_ms = j.stale_presence_ms.unwrap_or(DEFAULT_STALE_PRESENCE_MS);
                if !pstate.is_active(now_ms, stale_ms)
                    && now_ms.saturating_sub(last_fire_ms) < backoff_ms
                {
                    rt_j.note_idle_tick(j, now_ms);
                    continue;
                }
            }
            last_fire_ms = now_ms;
            n += 1;
            let slot_ms = u64::try_from(next_secs.max(0))
                .unwrap_or(0)
                .saturating_mul(1000);
            if !fire_trigger_once(&rt_j, &node, slot_ms, &emitter, secs, &stop).await {
                break;
            }
            rt_j.note_idle_tick(j, epoch_now_ms());
            if j.max_ticks.is_some_and(|m| n >= m) {
                break;
            }
        }
    } else {
        loop {
            let notified = rt_j.presence_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let now_ms = epoch_now_ms();
            let target_secs = rt_j.job_wait_secs(j, now_ms);
            let target_ms = target_secs.saturating_mul(1000);
            let elapsed_ms = now_ms.saturating_sub(last_fire_ms);
            let sleep_ms = target_ms.saturating_sub(elapsed_ms).max(1);
            let fired = tokio::select! {
                _ = stop.cancelled() => break,
                _ = &mut notified => false,
                _ = tokio::time::sleep(Duration::from_millis(sleep_ms)) => true,
            };
            if !fired {
                let now_after = epoch_now_ms();
                let new_target_ms = rt_j.job_wait_secs(j, now_after).saturating_mul(1000);
                if now_after.saturating_sub(last_fire_ms) < new_target_ms {
                    continue;
                }
            }
            let fire_ms = epoch_now_ms();
            if let Some(q) = effective_quiet {
                let fire_secs = (fire_ms / 1000) as i64;
                if q.contains_epoch_secs(fire_secs, tz) {
                    let Some(resume_secs) = q.next_allowed_epoch_secs(fire_secs, tz) else {
                        break;
                    };
                    let resume_ms = u64::try_from(resume_secs.max(0))
                        .unwrap_or(0)
                        .saturating_mul(1000);
                    let wait_ms = resume_ms.saturating_sub(fire_ms).max(1);
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => continue,
                    }
                }
            }
            let slot_clock_ms = rt_j
                .current_store()
                .and_then(|s| u64::try_from(s.now_ms()).ok())
                .unwrap_or(fire_ms);
            let period_ms = j.every_secs.max(1).saturating_mul(1000);
            let slot_ms = (slot_clock_ms / period_ms) * period_ms;
            last_fire_ms = fire_ms;
            n += 1;
            if !fire_trigger_once(&rt_j, &node, slot_ms, &emitter, secs, &stop).await {
                break;
            }
            rt_j.note_idle_tick(j, fire_ms);
            if j.max_ticks.is_some_and(|m| n >= m) {
                break;
            }
        }
    }
}

pub(crate) async fn run_job_tasks(
    rt: Arc<CronRuntime>,
    emitter: PluginEmitter,
    stop: CancellationToken,
) {
    let mut infra = JoinSet::new();
    infra.spawn(run_digest_flusher(
        Arc::clone(&rt),
        emitter.clone(),
        stop.clone(),
    ));
    infra.spawn(run_store_watcher(Arc::clone(&rt), stop.clone()));
    infra.spawn(crate::automation::dispatch::run_automation_daemon_tasks(
        Arc::clone(&rt),
        stop.clone(),
    ));

    let mut running: HashMap<
        TriggerScopeKey,
        (u64, CancellationToken, tokio::task::JoinHandle<()>),
    > = HashMap::new();
    let mut spawned_gen: HashMap<TriggerScopeKey, u64> = HashMap::new();

    loop {
        let trig_notif = rt.trigger_notify.notified();
        tokio::pin!(trig_notif);
        trig_notif.as_mut().enable();

        let snapshots = rt.active_trigger_snapshots();
        let active_map: HashMap<TriggerScopeKey, (u64, CronTriggerNode)> =
            snapshots.into_iter().map(|(k, g, n)| (k, (g, n))).collect();

        let to_stop: Vec<TriggerScopeKey> = running
            .iter()
            .filter_map(|(k, (g, _, _))| {
                let keep = active_map.get(k).is_some_and(|(ng, _)| ng == g);
                (!keep).then(|| k.clone())
            })
            .collect();
        let mut stopping = Vec::with_capacity(to_stop.len());
        for k in to_stop {
            if let Some((_, tok, jh)) = running.remove(&k) {
                tok.cancel();
                stopping.push(jh);
            }
        }
        for jh in stopping {
            let _ = jh.await;
        }
        spawned_gen.retain(|k, _| active_map.contains_key(k));

        for (k, (gen, node)) in active_map {
            if spawned_gen.get(&k) == Some(&gen) {
                continue;
            }
            spawned_gen.insert(k.clone(), gen);
            let child_stop = stop.child_token();
            let jh = tokio::spawn(run_single_trigger_task(
                Arc::clone(&rt),
                node,
                emitter.clone(),
                child_stop.clone(),
            ));
            running.insert(k, (gen, child_stop, jh));
        }

        tokio::select! {
            _ = stop.cancelled() => break,
            _ = &mut trig_notif => {},
        }
    }

    for (_, (_, tok, jh)) in running.drain() {
        tok.cancel();
        let _ = jh.await;
    }
    while infra.join_next().await.is_some() {}
    infra.abort_all();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn pid_alive(pid: u32) -> bool {
        #[cfg(target_os = "linux")]
        if let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) {
            return !status.lines().any(|l| l.starts_with("State:\tZ"));
        }
        i32::try_from(pid).is_ok_and(|raw| {
            raw > 1 && nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), None).is_ok()
        })
    }

    async fn wait_pid_file(path: &std::path::Path) -> u32 {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(raw) = std::fs::read_to_string(path) {
                if let Ok(pid) = raw.trim().parse::<u32>() {
                    return pid;
                }
            }
            assert!(tokio::time::Instant::now() < deadline, "pid file missing");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn wait_dead(pid: u32) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while pid_alive(pid) {
            assert!(tokio::time::Instant::now() < deadline, "pid {pid} still alive");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn run_command_pgid_reaps_grandchildren_on_exit_timeout_and_cancel() {
        let tmp = tempfile::tempdir().unwrap();

        // 1. Exit 0 captures stdout and reaps lingering detached grandchild.
        let p_exit = tmp.path().join("exit.pid");
        let mut c = Command::new("sh");
        c.args([
            "-c",
            &format!("sleep 60 </dev/null >/dev/null 2>&1 & echo $! > '{}'; printf hello", p_exit.display()),
        ]);
        let res = run_command_pgid(c, Duration::from_secs(5), None).await.unwrap();
        assert!(matches!(res, CommandRunOutcome::Exited { code: 0, ref stdout } if stdout == b"hello"));
        wait_dead(wait_pid_file(&p_exit).await).await;

        // 2. Timeout kills leader and detached grandchild.
        let p_to = tmp.path().join("timeout.pid");
        let mut c = Command::new("sh");
        c.args([
            "-c",
            &format!("sleep 60 & echo $! > '{}'; exec sleep 60", p_to.display()),
        ]);
        let res = run_command_pgid(c, Duration::from_millis(150), None).await.unwrap();
        assert!(matches!(res, CommandRunOutcome::TimedOut));
        wait_dead(wait_pid_file(&p_to).await).await;

        // 3. Cancellation kills leader and detached grandchild.
        let p_cancel = tmp.path().join("cancel.pid");
        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();
        let p_cancel_watch = p_cancel.clone();
        let canceller = tokio::spawn(async move {
            let _ = wait_pid_file(&p_cancel_watch).await;
            cancel_clone.cancel();
        });
        let mut c = Command::new("sh");
        c.args([
            "-c",
            &format!("sleep 60 & echo $! > '{}'; exec sleep 60", p_cancel.display()),
        ]);
        let res = run_command_pgid(c, Duration::from_secs(10), Some(&cancel))
            .await
            .unwrap();
        canceller.await.unwrap();
        assert!(matches!(res, CommandRunOutcome::Cancelled));
        wait_dead(wait_pid_file(&p_cancel).await).await;
    }
}
