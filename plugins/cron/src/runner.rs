//! Background digest flusher, Store trigger watcher, and dynamic per-trigger scheduler tasks.

use crate::contract::EVENT_CRON_FIRE;
use crate::presence::{effective_interval_secs, DEFAULT_STALE_PRESENCE_MS};
use crate::schedule::CronExpr;
use crate::trigger::{is_cron_trigger_store_event, CronTriggerNode, TriggerScopeKey};
use crate::{epoch_now_ms, CronJobConfig, CronRuntime, CronTickPayload, RouteOutcome};
use impromptu_host::plugin::PluginEmitter;
use impromptu_host::process::{run_command_pgid, CommandRunOutcome};
use impromptu_core::Event;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

const STORE_RECONCILE_POLL_MS: u64 = 1000;

fn fire_event(payload: CronTickPayload) -> Event {
    Event::new(
        EVENT_CRON_FIRE,
        serde_json::to_value(payload).unwrap_or_default(),
    )
}

async fn execute_job_text(j: &CronJobConfig, secs: u64, stop: &CancellationToken) -> String {
    let mut out = String::new();
    if let Some(cmd) = j.cmd.as_deref() {
        let mut c = std::process::Command::new("bash");
        c.args(["-c", cmd]);
        if let Ok(CommandRunOutcome::Exited {
            code: 0, stdout, ..
        }) = run_command_pgid(c, None, Duration::from_secs(secs.max(1)), Some(stop)).await
        {
            out = String::from_utf8_lossy(&stdout).into_owned();
        }
    }
    match (j.prompt.as_deref(), out.trim()) {
        (p, "") => p.unwrap_or("").into(),
        (None | Some(""), o) => o.into(),
        (Some(p), o) => format!("{p}\n{o}"),
    }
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
        let _ = rt.sync_from_store();
        let mut last_seq = store.head_seq().unwrap_or(0);
        let mut sub = store.subscribe_all().ok();
        loop {
            if stop.is_cancelled() {
                return;
            }
            let reattach = {
                let store_notif = rt.store_notify.notified();
                tokio::pin!(store_notif);
                store_notif.as_mut().enable();
                if let Some(ref mut s) = sub {
                    tokio::select! {
                        _ = stop.cancelled() => return,
                        _ = &mut store_notif => true,
                        notif = s.recv() => notif.is_none(),
                        _ = tokio::time::sleep(Duration::from_millis(STORE_RECONCILE_POLL_MS)) => false,
                    }
                } else {
                    tokio::select! {
                        _ = stop.cancelled() => return,
                        _ = &mut store_notif => true,
                        _ = tokio::time::sleep(Duration::from_millis(STORE_RECONCILE_POLL_MS)) => false,
                    }
                }
            };
            if reattach {
                break;
            }
            let head = store.head_seq().unwrap_or(last_seq);
            if head > last_seq {
                let should_sync = if head.saturating_sub(last_seq) > 256 {
                    true
                } else {
                    store
                        .events_since(last_seq, Some(256))
                        .map(|evs| evs.len() >= 256 || evs.iter().any(is_cron_trigger_store_event))
                        .unwrap_or(true)
                };
                last_seq = head;
                if should_sync {
                    let _ = rt.sync_from_store();
                }
            }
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
    let cron_expr = j.cron.as_deref().and_then(|s| CronExpr::parse(s).ok());
    if let Some(expr) = cron_expr {
        loop {
            let now_secs = (epoch_now_ms() / 1000) as i64;
            let Some(next_secs) = expr.next_fire_after(now_secs) else {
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
            if j.presence_aware && !j.urgent {
                let cron_base_secs = expr
                    .next_fire_after(next_secs)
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
            let text = tokio::select! {
                _ = stop.cancelled() => break,
                t = execute_job_text(j, secs, &stop) => t,
            };
            if let RouteOutcome::Emit(payload) =
                rt_j.route_output(&node, &text, None, epoch_now_ms(), None)
            {
                if !stop.is_cancelled() {
                    let _ = emitter.emit(fire_event(payload).into()).await;
                }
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
            last_fire_ms = fire_ms;
            n += 1;
            let text = tokio::select! {
                _ = stop.cancelled() => break,
                t = execute_job_text(j, secs, &stop) => t,
            };
            if let RouteOutcome::Emit(payload) =
                rt_j.route_output(&node, &text, None, epoch_now_ms(), None)
            {
                if !stop.is_cancelled() {
                    let _ = emitter.emit(fire_event(payload).into()).await;
                }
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
        for k in to_stop {
            if let Some((_, tok, jh)) = running.remove(&k) {
                tok.cancel();
                let _ = jh.await;
            }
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
