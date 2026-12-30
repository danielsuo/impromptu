// Unit regression tests for task-497:
// instant 0 ms pending task discussion reply & zero post-ack disappearance gap.

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(TEST_DIR, '../../../..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme' || specifier === '@imp/theme/index.js') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/components', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const stem = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (stem) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${stem}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

import type { OutboxEntry } from '../../../../clients/web/core/state.ts';
import type { TaskDetailPayload } from '../tasks_model.ts';
const { createState } = await import('../../../../clients/web/core/state.ts');
const { createMemoryTransport } = await import('../../../../clients/web/core/transports/memory.ts');
const tasksMod = await import('../index.ts');

function makeDetail(thread: TaskDetailPayload['thread'] = []): TaskDetailPayload {
  return {
    ok: true,
    store_id: 'default',
    task: {
      id: 'task-497-t1',
      title: 'Reply continuity task',
      status: 'in_progress',
      priority: 1,
      version: 3,
      updated_at: 10_000,
      tags: ['ui'],
      children_ids: [],
      depends_on: [],
      derived_from: [],
      prerequisites: [],
      discussion_thread_id: 'th-1',
    },
    ancestors: [],
    children: [],
    origins: [],
    prerequisites: [],
    thread_id: 'th-1',
    discussion_thread_id: 'th-1',
    thread_channel: 'main',
    shared_thread: false,
    thread,
    activity_thread_id: null,
    activity_thread: [],
    readiness_ready: true,
    readiness_unblocks_count: 0,
    timeline: [],
  };
}

describe('task-497: Tasks discussion reply instant 0 ms overlay & ack-to-refresh continuity', () => {
  it('overlays pending queued/inflight task.update reply immediately and retains acked reply across stale GET until server confirms by id/client_op_id', () => {
    const client = { fetch: async () => new Response('{}', { status: 200 }) };
    const opId = 'op-task-reply-001';
    const pendingEntry: OutboxEntry = {
      clientOpId: opId,
      storeId: 'default',
      door: 'two-way',
      dependsOn: [],
      preconditions: [],
      ops: [],
      baseSnapshot: {},
      status: 'inflight',
      attempts: 1,
      createdAt: 20_000,
      mergePolicy: 'cas',
      action: {
        kind: 'task.update',
        payload: {
          id: 'task-497-t1',
          body: { reply: 'Instant task reply!' },
        },
      },
      label: 'Reply task-497-t1',
    };

    // 1. Frame 0: outbox has inflight reply + recorded overlay -> projected immediately in detail.thread as pending.
    tasksMod.recordTaskReplyOverlay(client, {
      clientOpId: opId,
      taskId: 'task-497-t1',
      storeId: 'default',
      author: 'human:alice',
      body: 'Instant task reply!',
      createdAt: 20_000,
      pending: true,
    });
    const base = makeDetail([]);
    const p1 = tasksMod.applyTaskDetailOutboxOverlay('task-497-t1', base, [pendingEntry], 'default', {
      replyOverlays: tasksMod.listTaskReplyOverlays(client, 'task-497-t1', 'default'),
      viewer: 'alice',
    });
    assert.equal(p1.detail?.thread.length, 1);
    assert.equal(p1.detail?.thread[0]?.body, 'Instant task reply!');
    assert.equal(p1.detail?.thread[0]?.client_op_id, opId);
    assert.equal(p1.detail?.thread[0]?.pending_status, 'inflight');

    // 2. Server ACKs with server-assigned reply_id='msg-srv-77' and outbox retires,
    //    while a stale GET /api/tasks/task-497-t1 returns thread: []!
    tasksMod.confirmTaskReplyOverlay(client, opId, 'msg-srv-77', 'th-1');

    const p2 = tasksMod.applyTaskDetailOutboxOverlay('task-497-t1', makeDetail([]), [], 'default', {
      replyOverlays: tasksMod.listTaskReplyOverlays(client, 'task-497-t1', 'default'),
      viewer: 'alice',
    });
    assert.equal(p2.detail?.thread.length, 1, 'acked reply must NOT vanish when outbox retires before GET refresh');
    assert.equal(p2.detail?.thread[0]?.id, 'msg-srv-77');
    assert.equal(p2.detail?.thread[0]?.pending_status, undefined);

    // 3. Fresh GET arrives with server-assigned reply_id='msg-srv-77' -> reconciles 1:1 with 0 duplicates.
    const confirmedMsgs = [
      {
        id: 'msg-srv-77',
        author: 'human:alice',
        body: 'Instant task reply!',
        thread_id: 'th-1',
        node_id: 'task-497-t1',
        waiting_on: [],
        created_at: 20_005,
      },
    ];
    const confirmedDetail = makeDetail(confirmedMsgs);
    const p3 = tasksMod.applyTaskDetailOutboxOverlay('task-497-t1', confirmedDetail, [], 'default', {
      replyOverlays: tasksMod.listTaskReplyOverlays(client, 'task-497-t1', 'default'),
      viewer: 'alice',
    });
    assert.equal(p3.detail?.thread.length, 1, 'must reconcile 1:1 with 0 duplicates');
    assert.equal(p3.detail?.thread[0]?.id, 'msg-srv-77');
    assert.equal(p3.detail?.thread[0]?.pending_status, undefined);

    // 4. Pruning after confirmation + store/auth wipe removes overlay cleanly with zero ghost rows.
    tasksMod.pruneConfirmedTaskReplyOverlays(client, 'task-497-t1', 'default', confirmedMsgs);
    assert.equal(tasksMod.listTaskReplyOverlays(client, 'task-497-t1', 'default').length, 0);
    const p4 = tasksMod.applyTaskDetailOutboxOverlay('task-497-t1', makeDetail([]), [], 'default', {
      replyOverlays: tasksMod.listTaskReplyOverlays(client, 'task-497-t1', 'default'),
      viewer: 'alice',
    });
    assert.equal(p4.detail?.thread.length, 0, 'pruned reply must not resurrect on subsequent empty snapshot');
  });

  it('prevents cross-store leakage and clears retained replies on clearTasksMemoryCache', () => {
    const client = { fetch: async () => new Response('{}', { status: 200 }) };
    tasksMod.recordTaskReplyOverlay(client, {
      clientOpId: 'op-a',
      taskId: 'task-497-t1',
      storeId: 'store-a',
      author: 'human:alice',
      body: 'Store A secret reply',
      createdAt: 30_000,
      pending: false,
      replyId: 'msg-store-a',
    });
    const inStoreB = tasksMod.applyTaskDetailOutboxOverlay('task-497-t1', makeDetail([]), [], 'store-b', {
      replyOverlays: tasksMod.listTaskReplyOverlays(client, 'task-497-t1', 'store-b'),
    });
    assert.equal(inStoreB.detail?.thread.length, 0, 'acked reply from store-a must never appear in store-b');

    tasksMod.clearTasksMemoryCache(client, 'auth');
    assert.equal(tasksMod.listTaskReplyOverlays(client, 'task-497-t1', 'store-a').length, 0, 'auth wipe clears retained replies');
  });

  it('hands off pre-enqueue pending overlay to state.outbox so cancelQueued, dismissOp, take-server, and keep-mine leave 0 ghost rows and 0 duplicates', async () => {
    const baseTransport = createMemoryTransport({ storeId: 'default' });
    const offlineState = createState({
      transport: {
        ...baseTransport,
        connect(_cursor, onEvent, sig) {
          queueMicrotask(() => {
            if (!sig.aborted) onEvent({ kind: 'status', state: 'offline' });
          });
        },
      },
      storeId: 'default',
      storage: null,
      channelFactory: null,
      url: null,
      retryBaseMs: 5,
    });
    await offlineState.ready;
    const client = { fetch: async () => new Response('{}', { status: 200 }) };

    // 1. Frame 0 (while prepare() is in flight) renders from replyOverlays; once enqueued, replyOverlays
    //    hands off to state.outbox so cancelQueued leaves 0 ghost rows.
    let releasePrep!: () => void;
    const prepGate = new Promise<void>((r) => { releasePrep = r; });
    const submitP = tasksMod.submitTaskUpdate({
      client,
      outbox: offlineState,
      taskId: 'task-497-t1',
      input: { reply: 'Cancel me', client_op_id: 'op-cancel-1' },
      prepare: () => prepGate,
    });
    const f0 = tasksMod.applyTaskDetailOutboxOverlay('task-497-t1', makeDetail([]), offlineState.outbox.peek(), 'default', {
      replyOverlays: tasksMod.listTaskReplyOverlays(client, 'task-497-t1', 'default'),
    });
    assert.equal(f0.detail?.thread.length, 1, 'frame-0 reply visible while prepare() awaits');
    assert.equal(f0.detail?.thread[0]?.pending_status, 'queued');

    releasePrep();
    const resCancel = await submitP;
    assert.equal(resCancel.queued, true);
    assert.equal(tasksMod.listTaskReplyOverlays(client, 'task-497-t1', 'default').length, 0, 'pending placeholder handed off to state.outbox');
    const afterEnqueue = tasksMod.applyTaskDetailOutboxOverlay('task-497-t1', makeDetail([]), offlineState.outbox.peek(), 'default', {
      replyOverlays: tasksMod.listTaskReplyOverlays(client, 'task-497-t1', 'default'),
    });
    assert.equal(afterEnqueue.detail?.thread.length, 1, 'outbox renders queued reply after handoff');

    const cancelled = await offlineState.cancelQueued('op-cancel-1');
    assert.equal(cancelled.ok, true);
    const afterCancel = tasksMod.applyTaskDetailOutboxOverlay('task-497-t1', makeDetail([]), offlineState.outbox.peek(), 'default', {
      replyOverlays: tasksMod.listTaskReplyOverlays(client, 'task-497-t1', 'default'),
    });
    assert.equal(afterCancel.detail?.thread.length, 0, 'cancelQueued must leave 0 ghost rows');
    offlineState.dispose();

    // 2. Live outbox: failed + dismissOp, 409 take-server, and 409 keep-mine (fresh clientOpId) -> 0 ghosts & 0 duplicates.
    let mode: 'fail' | 'conflict' | 'ok' = 'fail';
    const liveClient = {
      fetch: async () => {
        if (mode === 'fail') {
          return new Response(JSON.stringify({ ok: false, error: 'Validation failed' }), { status: 400, headers: { 'content-type': 'application/json' } });
        }
        if (mode === 'conflict') {
          return new Response(JSON.stringify({ ok: false, error: 'version conflict', current_version: 5 }), { status: 409, headers: { 'content-type': 'application/json' } });
        }
        return new Response(JSON.stringify({ ok: true, reply_id: 'msg-srv-keep-1', discussion_thread_id: 'th-1', seq: 15 }), { status: 200, headers: { 'content-type': 'application/json' } });
      },
    };
    const liveState = createState({
      transport: createMemoryTransport({ storeId: 'default' }),
      storeId: 'default',
      storage: null,
      channelFactory: null,
      url: null,
      retryBaseMs: 5,
    });
    await liveState.ready;
    tasksMod.registerTaskOutboxExecutors({ state: liveState, client: liveClient });

    const waitStatus = async (opId: string, want: string): Promise<void> => {
      for (let i = 0; i < 60; i++) {
        if (liveState.outbox.peek().some((e) => e.clientOpId === opId && e.status === want)) return;
        await new Promise((r) => setTimeout(r, 5));
      }
      throw new Error(`timed out waiting for ${opId} -> ${want}`);
    };

    // 2a. 400 validation fail -> dismissOp leaves 0 ghost rows.
    mode = 'fail';
    await tasksMod.submitTaskUpdate({
      client: liveClient,
      outbox: liveState,
      taskId: 'task-497-t1',
      input: { reply: 'Rejected reply', client_op_id: 'op-fail-1' },
    });
    await waitStatus('op-fail-1', 'failed');
    liveState.dismissOp('op-fail-1');
    for (let i = 0; i < 40 && liveState.outbox.peek().length > 0; i++) await new Promise((r) => setTimeout(r, 5));
    const afterDismiss = tasksMod.applyTaskDetailOutboxOverlay('task-497-t1', makeDetail([]), liveState.outbox.peek(), 'default', {
      replyOverlays: tasksMod.listTaskReplyOverlays(liveClient, 'task-497-t1', 'default'),
    });
    assert.equal(afterDismiss.detail?.thread.length, 0, 'dismissOp on failed reply must leave 0 ghost rows');

    // 2b. 409 conflict -> take-server leaves 0 ghost rows.
    mode = 'conflict';
    await tasksMod.submitTaskUpdate({
      client: liveClient,
      outbox: liveState,
      taskId: 'task-497-t1',
      input: { reply: 'Conflict drop', expected_version: 3, client_op_id: 'op-conf-drop' },
    });
    await waitStatus('op-conf-drop', 'conflict');
    await liveState.resolveConflict('op-conf-drop', 'take-server');
    for (let i = 0; i < 40 && liveState.outbox.peek().length > 0; i++) await new Promise((r) => setTimeout(r, 5));
    const afterTakeServer = tasksMod.applyTaskDetailOutboxOverlay('task-497-t1', makeDetail([]), liveState.outbox.peek(), 'default', {
      replyOverlays: tasksMod.listTaskReplyOverlays(liveClient, 'task-497-t1', 'default'),
    });
    assert.equal(afterTakeServer.detail?.thread.length, 0, 'take-server must leave 0 ghost rows');

    // 2c. 409 conflict -> keep-mine mints a fresh clientOpId with 0 duplicates, then confirms cleanly.
    mode = 'conflict';
    await tasksMod.submitTaskUpdate({
      client: liveClient,
      outbox: liveState,
      taskId: 'task-497-t1',
      input: { reply: 'Conflict keep', expected_version: 3, client_op_id: 'op-conf-keep' },
    });
    await waitStatus('op-conf-keep', 'conflict');
    mode = 'ok';
    await liveState.resolveConflict('op-conf-keep', 'keep-mine');
    for (let i = 0; i < 60 && liveState.outbox.peek().some((e) => e.status !== 'acked'); i++) {
      await new Promise((r) => setTimeout(r, 5));
    }
    const afterKeepMine = tasksMod.applyTaskDetailOutboxOverlay('task-497-t1', makeDetail([]), liveState.outbox.peek(), 'default', {
      replyOverlays: tasksMod.listTaskReplyOverlays(liveClient, 'task-497-t1', 'default'),
    });
    assert.equal(afterKeepMine.detail?.thread.length, 1, 'keep-mine rename must leave 0 duplicates');
    assert.equal(afterKeepMine.detail?.thread[0]?.id, 'msg-srv-keep-1');
    assert.equal(afterKeepMine.detail?.thread[0]?.pending_status, undefined);

    // 3. If executor already ran synchronously and called confirmTaskReplyOverlay before enqueueTaskUpdate returned,
    //    submitTaskUpdate must preserve the pending:false ack bridge.
    const syncConfirmedOutbox = {
      sync: { value: { phase: 'live', storeId: 'default' }, peek: () => ({ phase: 'live', storeId: 'default' }) },
      outbox: { value: [], peek: () => [] },
      enqueue: async (tx: { readonly clientOpId: string }) => {
        tasksMod.confirmTaskReplyOverlay(liveClient, tx.clientOpId, 'msg-srv-sync', 'th-1');
        return { clientOpId: tx.clientOpId, status: 'acked' };
      },
    };
    await tasksMod.submitTaskUpdate({
      client: liveClient,
      outbox: syncConfirmedOutbox as never,
      taskId: 'task-497-t1',
      input: { reply: 'Sync settled', client_op_id: 'op-sync-ack' },
    });
    const ovSync = tasksMod.listTaskReplyOverlays(liveClient, 'task-497-t1', 'default').find((o) => o.clientOpId === 'op-sync-ack');
    assert.equal(ovSync?.pending, false, 'confirmed ack bridge must be preserved when executor settles synchronously');
    assert.equal(ovSync?.replyId, 'msg-srv-sync');

    liveState.dispose();
  });
});
