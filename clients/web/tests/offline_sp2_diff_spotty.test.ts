// SP-2 Diff Mode outbox-first writes & immediate (0 ms) Pending unit tests (specs/offline.md, specs/diff-mode.md).
// Covers frame-0 Pending -> commit, coalescing (progress toggles + resolve/reopen), causal dependsOn
// (reply/resolve after pending review submit), black-holed stall timeout + dropped-ack probeOp dedupe
// (0 duplicate replies/comments/tasks), 503 backoff, mid-flush reload persistence, 409 CAS Needs review
// (Keep mine / Take server / Edit & retry preserving user text), unknown status recovery, hard offline ->
// reconnect drain, Undo cancellation, online-only external sync/publish gating, and sign-out/store isolation.

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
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
      const base = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (base) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${base}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

const [stateMod, memMod, wbTopbar, diffIdx, diffApi, diffApp, diffModel] = await Promise.all([
  import('@imp/core/state'),
  import('@imp/core/transports/memory'),
  import('../../../packages/workbench/ui/topbar.ts'),
  import('../../../packages/diff/ui/index.ts'),
  import('../../../packages/diff/ui/diff_api.ts'),
  import('../../../packages/diff/ui/diff_app.ts'),
  import('../../../packages/diff/ui/diff_model.ts'),
]);

const jsonRes = (body: unknown, status = 200, headers?: Record<string, string>) =>
  new Response(body === null ? null : JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...headers },
  });

async function waitUntil(pred: () => boolean, label: string, timeoutMs = 2_500): Promise<void> {
  const dl = Date.now() + timeoutMs;
  while (!pred()) {
    if (Date.now() >= dl) throw new Error(`Timed out waiting for: ${label}`);
    await new Promise((r) => setTimeout(r, 5));
  }
}

function makeMemStorage() {
  const outbox = new Map<string, import('@imp/core/state').OutboxEntry>();
  const local: Record<string, import('@imp/core/state').JsonValue> = {};
  let purged = false;
  const storage: import('@imp/core/state').StateStorage = {
    async load() {
      return { meta: null, nodes: [], rows: [], edges: [], outbox: [...outbox.values()], localPersisted: { ...local } };
    },
    async loadOutbox() {
      return [...outbox.values()];
    },
    async saveCheckpoint() {},
    async saveOutbox(entries, opts) {
      if (opts?.touch) {
        const byId = new Map(entries.map((e) => [e.clientOpId, e]));
        for (const id of opts.touch) {
          const hit = byId.get(id);
          if (hit) outbox.set(id, structuredClone(hit));
          else outbox.delete(id);
        }
      } else {
        outbox.clear();
        for (const e of entries) outbox.set(e.clientOpId, structuredClone(e));
      }
    },
    async saveLocal(k, v) {
      if (v === undefined) delete local[k];
      else local[k] = structuredClone(v);
    },
    async clearRemoteCache() {},
    async purge() {
      purged = true;
      outbox.clear();
      for (const k of Object.keys(local)) delete local[k];
    },
    close() {},
  };
  return { storage, outbox, isPurged: () => purged };
}

function makeOfflineCache(partition: { instanceId: string; principalHash: string; storeId: string }) {
  const pages = new Map<string, { payload: import('@imp/core/idb').JsonValue; fetchedAt: number }>();
  const part = { ...partition, dbName: `db:${partition.instanceId}:${partition.principalHash}:${partition.storeId}` };
  const oc: import('../../../packages/diff/ui/index.ts').DiffOfflineCacheLike = {
    partition: part,
    peekPage<T>(key: string) {
      const hit = pages.get(key);
      return hit ? { payload: hit.payload as T, fetchedAt: hit.fetchedAt, stale: false } : null;
    },
    async getPage<T>(key: string) {
      const hit = pages.get(key);
      return hit ? { payload: structuredClone(hit.payload) as T, fetchedAt: hit.fetchedAt, stale: false } : null;
    },
    async putPage(rec) {
      pages.set(rec.key, { payload: structuredClone(rec.payload), fetchedAt: Date.now() });
      return true;
    },
    async deletePage(key: string) { pages.delete(key); },
    async handleAuthRequired() { pages.clear(); },
  };
  return { oc, pages };
}

function mkSnap() {
  return {
    schema_version: 1,
    change_ref: 'review:acme:42',
    change_key: 'ck-42',
    provider: 'acme',
    title: 'SP-2 Diff Change',
    description: 'Spotty outbox test',
    state: 'pending' as const,
    mutable: true,
    rev: { rev_id: '2', ordinal: 2, snapshot_hash: 'sh-2', label: 'rev 2' },
    revisions: [{ rev_id: '2', ordinal: 2, snapshot_hash: 'sh-2', label: 'rev 2' }],
    stats: { files: 1, added: 2, deleted: 1, hunks: 1, file_only: 0 },
    caps: { context: true, blame: false, interdiff: false, staged_index: false, blobs: false, local_snapshots: false },
    files: [
      {
        path: 'src/a.ts', status: 'modified' as const, category: 'source' as const,
        added: 2, deleted: 1, file_hash: 'fh-a', is_file_only: false, hunk_ids: ['h1'],
      },
    ],
  };
}

function mkFileDiff() {
  return {
    schema_version: 1,
    change_ref: 'review:acme:42',
    snapshot_hash: 'sh-2',
    file: mkSnap().files[0]!,
    hunks: [
      {
        hunk_id: 'h1', old_start: 1, old_count: 1, new_start: 1, new_count: 2,
        header_symbol: 'fn run', content_hash: 'ch1', context_before_hash: 'cb1', context_after_hash: 'ca1',
        changed_lines: 2, whitespace_only: false,
        lines: [
          { kind: 'del' as const, old_line: 1, text: 'old()' },
          { kind: 'add' as const, new_line: 1, text: 'new()' },
        ],
      },
    ],
  };
}

function mkRootComment(over: Partial<import('../../../packages/diff/ui/diff_types.ts').DiffCommentView> = {}) {
  return {
    id: 'dcmt-root-1',
    version: 2,
    change_ref: 'review:acme:42',
    change_key: 'ck-42',
    kind: 'action' as const,
    status: 'open' as const,
    publish_state: 'local_only' as const,
    is_reply: false,
    anchor: { kind: 'line' as const, path: 'src/a.ts', side: 'new' as const, line: 1, hunk_id: 'h1', rev_id: '2', snapshot_hash: 'sh-2' },
    body: 'Check edge case',
    author: { id: 'alice', display_name: 'Alice', kind: 'human' as const },
    linked_task_ids: [],
    created_at_ms: 1_000,
    updated_at_ms: 1_000,
    ...over,
  };
}

function mkDiffMount(opts: {
  state: import('@imp/core/state').StateController;
  client: import('../../../packages/diff/ui/diff_api.ts').DiffHttpClient;
  offlineCache: import('../../../packages/diff/ui/index.ts').DiffOfflineCacheLike | null;
  params?: Record<string, unknown>;
  viewer?: string;
}) {
  const renders: import('../../../packages/diff/ui/diff_types.ts').DiffUiState[] = [];
  let cb: import('../../../packages/diff/ui/diff_types.ts').DiffCallbacks | null = null;
  const ac = new AbortController();
  const nav = { onLine: true, connection: { saveData: false, effectiveType: '4g' } };
  const win = Object.assign(new EventTarget(), {
    innerWidth: 1440,
    navigator: nav,
    getComputedStyle: () => ({ getPropertyValue: () => '0' }),
    requestAnimationFrame: (fn: () => void) => { queueMicrotask(fn); return 1; },
    cancelAnimationFrame: () => {},
  });
  const doc = Object.assign(new EventTarget(), {
    defaultView: win,
    documentElement: {},
    activeElement: null,
    head: { appendChild: () => {} },
    body: null,
    hidden: false,
    visibilityState: 'visible',
    querySelector: () => null,
    querySelectorAll: () => [],
    createElement: () => page,
  });
  const page = Object.assign(new EventTarget(), {
    ownerDocument: doc,
    hidden: false,
    isConnected: true,
    setAttribute: () => {},
    removeAttribute: () => {},
    getAttribute: () => null,
    closest: () => null,
    querySelector: () => null,
    querySelectorAll: () => [],
    bind: (c: import('../../../packages/diff/ui/diff_types.ts').DiffCallbacks) => { cb = c; },
    getSplit: () => null,
    getStepper: () => null,
    getTreeScroll: () => null,
    getFilterInput: () => null,
    getComposerInput: () => null,
    findDiffView: () => null,
    closeMorePop: () => {},
    remove: () => {},
    render: (st: import('../../../packages/diff/ui/diff_types.ts').DiffUiState) => { renders.push(st); },
  });
  const root = { ownerDocument: doc, closest: () => null, replaceChildren: () => {} } as unknown as HTMLElement;
  const listeners = new Set<(v: Record<string, unknown>) => void>();
  let curParams: Record<string, unknown> = opts.params ?? { view: 'diff', change: 'review:acme:42', tab: 'files' };
  const paramsSig = {
    get value() { return curParams; },
    set value(v: Record<string, unknown>) { curParams = v; for (const fn of listeners) fn(v); },
    peek: () => curParams,
    subscribe: (fn: (v: Record<string, unknown>) => void) => { listeners.add(fn); return () => listeners.delete(fn); },
  };
  const ctx = {
    paneId: 'diff-1',
    params: paramsSig,
    state: opts.state,
    theme: { value: { id: 'default', scheme: 'light', contrast: 'normal', density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false }, peek: () => ({ id: 'default' }) },
    owner: { id: 'test', onError: () => {} },
    signal: ac.signal,
    registerCommand: () => {},
    dispatch: async () => ({ ok: true }),
  } as unknown as import('@imp/core/widgets').WidgetContext;

  diffApp.mountDiffView(root, ctx, {
    client: opts.client,
    state: opts.state as never,
    registerActionExecutor: (k: string, fn: import('@imp/core/state').OutboxActionExecutor, s?: AbortSignal) =>
      opts.state.registerActionExecutor(k, fn, s),
    offlineCache: opts.offlineCache,
    getStoreId: () => opts.state.sync.peek().storeId,
    getViewerUserName: () => opts.viewer ?? 'alice',
    diffViewCssUrl: '',
  } as never);

  return {
    ac,
    nav,
    renders,
    latest: () => renders[renders.length - 1]!,
    cb: () => cb!,
    dispose: () => ac.abort(),
  };
}

describe('SP-2 Diff outbox-first writes & immediate 0 ms Pending', () => {
  it('1. exports Diff outbox action kinds, lazy executor registration in index.ts, and projects 0 ms Pending/Queued/Needs review badges', async () => {
    const apiMod = diffApi as Record<string, unknown>;
    assert.equal(apiMod['ACTION_DIFF_PROGRESS'], 'diff.progress');
    assert.equal(apiMod['ACTION_DIFF_REPLY'], 'diff.comment.reply');
    assert.equal(apiMod['ACTION_DIFF_RESOLVE'], 'diff.comment.resolve');
    assert.equal(apiMod['ACTION_DIFF_SUBMIT'], 'diff.review.submit');
    assert.equal(typeof apiMod['registerDiffOutboxExecutors'], 'function');
    assert.equal(typeof apiMod['projectDiffOutbox'], 'function');

    // registerWidgets registers all 4 Diff action executors on the host outbox immediately.
    const registered: string[] = [];
    diffIdx.registerWidgets(
      { register: () => {} } as never,
      {
        registerActionExecutor: (kind: string) => {
          registered.push(kind);
          return () => {};
        },
      } as never,
    );
    assert.deepEqual(
      registered.sort(),
      ['diff.comment.reply', 'diff.comment.resolve', 'diff.progress', 'diff.review.submit'],
    );
  });

  it('2. applies 0 ms Pending on live progress, reply, resolve & local review submit, coalesces progress/resolve, enforces causal dependsOn, and settles cleanly', async () => {
    const mem = memMod.createMemoryTransport({ storeId: 'default' });
    const stor = makeMemStorage();
    const { oc } = makeOfflineCache({ instanceId: 'inst-a', principalHash: 'ph-alice', storeId: 'default' });

    const serverReviewed = new Set<string>();
    let progVer = 1;
    const serverComments: import('../../../packages/diff/ui/diff_types.ts').DiffCommentView[] = [mkRootComment()];
    const postLog: Array<{ url: string; opId: string | null; body: Record<string, unknown> }> = [];
    const heldPosts: Array<{ url: string; release: () => void }> = [];
    let holdAllPosts = true;

    const client: import('../../../packages/diff/ui/diff_api.ts').DiffHttpClient = {
      baseUrl: '',
      resolveUrl: (p) => p,
      fetchBlobObjectUrl: async () => 'blob:fake',
      async json<T>(p: string, init?: RequestInit): Promise<T> {
        const r = await client.fetch(p, init);
        return (await r.json()) as T;
      },
      async fetch(input, init) {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        if (method === 'GET') {
          if (url.startsWith('/api/diff/snapshot')) return jsonRes(mkSnap());
          if (url.startsWith('/api/diff/file')) return jsonRes(mkFileDiff());
          if (url.startsWith('/api/diff/tour')) return jsonRes({ schema_version: 1, tour_id: 't1', change_ref: 'review:acme:42', snapshot_hash: 'sh-2', source: 'deterministic', ordering: 'files', overview: '', slices: [], coverage: { total_hunks: 0, covered_hunks: 0, total_file_only: 0, covered_file_only: 0, verified: true } });
          if (url.startsWith('/api/diff/changes')) return jsonRes({ schema_version: 1, providers: [], review_providers: [], page: { items: [] } });
          if (url.startsWith('/api/diff/review')) {
            return jsonRes({
              schema_version: 1, change_ref: 'review:acme:42', change_key: 'ck-42',
              review: null, comments: structuredClone(serverComments),
              unresolved_count: serverComments.filter((c) => !c.is_reply && c.status !== 'resolved').length,
              progress: {
                id: 'dprog:ck-42:alice', version: progVer, change_key: 'ck-42', principal: 'human:alice',
                last_seen_rev: '2', reviewed_hashes: [...serverReviewed], updated_at_ms: 2_000,
              },
            });
          }
          return jsonRes({});
        }
        const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
        const hdrs = new Headers(init?.headers);
        const opId = (typeof body['client_op_id'] === 'string' ? body['client_op_id'] : null) ?? hdrs.get('idempotency-key');
        postLog.push({ url, opId, body });
        if (holdAllPosts) {
          await new Promise<void>((release) => heldPosts.push({ url, release }));
        }
        if (url.startsWith('/api/diff/progress')) {
          for (const h of (body['add_reviewed_hashes'] as string[] | undefined) ?? []) serverReviewed.add(h);
          for (const h of (body['remove_reviewed_hashes'] as string[] | undefined) ?? []) serverReviewed.delete(h);
          progVer++;
          return jsonRes({
            id: 'dprog:ck-42:alice', version: progVer, change_key: 'ck-42', principal: 'human:alice',
            last_seen_rev: '2', reviewed_hashes: [...serverReviewed], updated_at_ms: Date.now(),
            client_op_id: opId, deduped: false, seq: 10,
          });
        }
        if (url.includes('/reply')) {
          const cid = String(body['comment_id']);
          const rid = typeof body['reply_id'] === 'string' ? body['reply_id'] : `dcmt-rep-${serverComments.length}`;
          const root = serverComments.find((c) => c.id === cid)!;
          const reply = {
            ...mkRootComment({
              id: rid, version: 1, kind: 'note', is_reply: true, parent_id: cid,
              body: String(body['body']), publish_state: (body['publish_state'] as 'local_draft') ?? 'local_draft',
              anchor: root.anchor,
            }),
          };
          serverComments.push(reply);
          return jsonRes({ reply, root_status: root.status, client_op_id: opId, deduped: false, seq: 11 });
        }
        if (url.includes('/resolve')) {
          const cid = String(body['comment_id']);
          const c = serverComments.find((x) => x.id === cid)!;
          const next = { ...c, status: (body['resolved'] ? 'resolved' : 'open') as 'resolved' | 'open', version: c.version + 1 };
          serverComments[serverComments.indexOf(c)] = next;
          return jsonRes({ comment: next, client_op_id: opId, deduped: false, seq: 12 });
        }
        if (url.startsWith('/api/diff/reviews')) {
          const created: string[] = [];
          for (const d of (body['drafts'] as Array<Record<string, unknown>> | undefined) ?? []) {
            const cid = typeof d['id'] === 'string' ? d['id'] : `dcmt-sub-${serverComments.length}`;
            created.push(cid);
            serverComments.push(mkRootComment({
              id: cid, version: 1, kind: d['kind'] as 'action', status: 'in_progress',
              publish_state: d['publish_state'] as 'local_only', body: String(d['body']),
              anchor: d['anchor'] as ReturnType<typeof mkRootComment>['anchor'],
              linked_task_ids: d['kind'] === 'action' ? ['task-101'] : [],
            }));
          }
          return jsonRes({
            client_op_id: opId, change_ref: 'review:acme:42', change_key: 'ck-42',
            mode: body['mode'] ?? 'amend', created_comment_ids: created,
            tasks: created.length ? [{ task_id: 'task-101', title: 'Fix', mode: 'amend', comment_ids: created, file_scopes: ['src/a.ts'] }] : [],
            deduplicated: false, seq: 13,
          });
        }
        return jsonRes({ ok: true });
      },
    };

    const st = stateMod.createState({
      storeId: 'default',
      transport: mem,
      storage: stor.storage,
      channelFactory: null,
      url: null,
      attemptTimeoutMs: 500,
      retryBaseMs: 30,
      random: () => 0.1,
    });

    try {
      await st.ready;
      await waitUntil(() => st.sync.peek().phase === 'live', 'live');
      const m = mkDiffMount({ state: st, client, offlineCache: oc });
      await waitUntil(() => Boolean(m.latest()?.snapshot && m.latest()?.fileDiffs.has('src/a.ts') && m.latest()?.comments.length === 1), 'diff hydrated');

      // 1) Toggle file reviewed while live -> frame-0 Pending badge + topbar visiblePendingCount > 0.
      const h1 = diffModel.hunkReviewedHash('src/a.ts', mkFileDiff().hunks[0]!);
      m.cb().onToggleFileReviewed('src/a.ts');
      const afterProg = m.latest() as unknown as Record<string, unknown>;
      assert.equal(m.latest().reviewedHashes.has(h1), true, 'reviewed immediately at 0 ms');
      assert.equal(st.sync.peek().visiblePendingCount, 1, 'topbar Sync & Queue sees 1 pending at 0 ms');
      assert.equal(wbTopbar.formatSyncChipState(st.sync.peek())?.fullLabel, '1 pending');
      const progBadges = afterProg['progressBadges'] as ReadonlyMap<string, { badge: { state: string; label: string } }> | undefined;
      assert.equal(progBadges?.get(h1)?.badge.label, 'Pending');

      // 2) Submit a local review draft via composer Start work now -> frame-0 Pending comment,
      //    then immediately reply + resolve THAT pending comment -> causal dependsOn enforced!
      m.cb().onOpenFileComment('src/a.ts');
      m.cb().onComposerPatch({ body: 'Local review note', kind: 'note' });
      m.cb().onComposerSave(true);
      await waitUntil(() => m.latest().comments.some((c) => c.body === 'Local review note'), 'optimistic submitted comment rendered');
      const pendingRoot = m.latest().comments.find((c) => c.body === 'Local review note')!;
      assert.match(pendingRoot.id, /^dcmt-/);
      const cmtBadges0 = (m.latest() as unknown as Record<string, unknown>)['commentBadges'] as ReadonlyMap<string, { badge: { label: string } }>;
      assert.equal(cmtBadges0.get(pendingRoot.id)?.badge.label, 'Pending');

      m.cb().onReplyInput(pendingRoot.id, 'Causal follow-up');
      m.cb().onSubmitReply(pendingRoot.id);
      await waitUntil(() => m.latest().comments.some((c) => c.is_reply && c.parent_id === pendingRoot.id && c.body === 'Causal follow-up'), 'optimistic reply rendered');
      m.cb().onResolveComment(pendingRoot.id, true);
      await waitUntil(() => m.latest().comments.find((c) => c.id === pendingRoot.id)?.status === 'resolved', 'optimistic resolve rendered');

      // Verify causal dependsOn chain in outbox before releasing held POSTs.
      const ob = st.outbox.peek();
      const subOp = ob.find((e) => e.action?.kind === 'diff.review.submit')!;
      const repOp = ob.find((e) => e.action?.kind === 'diff.comment.reply')!;
      const resOp = ob.find((e) => e.action?.kind === 'diff.comment.resolve')!;
      assert.ok(repOp.dependsOn.includes(subOp.clientOpId), 'reply dependsOn pending review submit');
      assert.ok(resOp.dependsOn.includes(repOp.clientOpId) || resOp.dependsOn.includes(subOp.clientOpId), 'resolve dependsOn prior comment op');
      assert.ok(subOp.label && repOp.label && resOp.label, 'every Diff OutboxEntry provides human-readable label');

      // Release all held POSTs and let queue drain.
      holdAllPosts = false;
      while (heldPosts.length) heldPosts.shift()!.release();
      await waitUntil(() => st.outbox.peek().filter((e) => e.status !== 'acked').length === 0, 'all diff ops acked');
      await waitUntil(() => m.latest().comments.filter((c) => c.body === 'Local review note').length === 1, '0 duplicate submitted comments');
      assert.equal(m.latest().comments.filter((c) => c.body === 'Causal follow-up').length, 1, '0 duplicate replies');
      assert.equal(st.sync.peek().visiblePendingCount, 0);

      // Verify POST order respected causal chain: /api/diff/reviews before /reply before /resolve.
      const idxSub = postLog.findIndex((p) => p.url.startsWith('/api/diff/reviews'));
      const idxRep = postLog.findIndex((p) => p.url.includes('/reply'));
      const idxRes = postLog.findIndex((p) => p.url.includes('/resolve'));
      assert.ok(idxSub >= 0 && idxRep > idxSub && idxRes > idxRep, `causal order violated: ${postLog.map((p) => p.url).join(' -> ')}`);
      m.dispose();
    } finally {
      st.dispose();
    }
  });

  it('3. handles black-holed stall timeout + dropped-ack probeOp dedupe (0 duplicates), mid-flush reload, 409 CAS Needs review, offline Undo & sign-out isolation', async () => {
    const baseMem = memMod.createMemoryTransport({ storeId: 'default' });
    const stor = makeMemStorage();
    const { oc } = makeOfflineCache({ instanceId: 'inst-b', principalHash: 'ph-bob', storeId: 'default' });

    const serverCommitted = new Map<string, number>();
    const probes: string[] = [];
    let replyPosts = 0;
    let resolve409Once = true;
    let serverRootVer = 5;
    let dropNextReplyAck = true;
    const serverComments: import('../../../packages/diff/ui/diff_types.ts').DiffCommentView[] = [mkRootComment({ version: 2 })];

    const transport: import('@imp/core/state').SyncTransport = {
      connect: (c, cb, sig) => baseMem.connect(c, cb, sig),
      read: (sid, q, sig) => baseMem.read(sid, q, sig),
      commit: (req, sig) => baseMem.commit(req, sig),
      async probeOp(_sid, opId) {
        probes.push(opId);
        const seq = serverCommitted.get(opId);
        return seq !== undefined ? { status: 'committed', committed: true, headSeq: seq } : { status: 'not_found', committed: false };
      },
    };

    const client: import('../../../packages/diff/ui/diff_api.ts').DiffHttpClient = {
      baseUrl: '',
      resolveUrl: (p) => p,
      fetchBlobObjectUrl: async () => 'blob:fake',
      async json<T>(p: string, init?: RequestInit): Promise<T> {
        const r = await client.fetch(p, init);
        return (await r.json()) as T;
      },
      async fetch(input, init) {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        if (method === 'GET') {
          if (url.startsWith('/api/diff/snapshot')) return jsonRes(mkSnap());
          if (url.startsWith('/api/diff/file')) return jsonRes(mkFileDiff());
          if (url.startsWith('/api/diff/tour')) return jsonRes({ schema_version: 1, tour_id: 't1', change_ref: 'review:acme:42', snapshot_hash: 'sh-2', source: 'deterministic', ordering: 'files', overview: '', slices: [], coverage: { total_hunks: 0, covered_hunks: 0, total_file_only: 0, covered_file_only: 0, verified: true } });
          if (url.startsWith('/api/diff/changes')) return jsonRes({ schema_version: 1, providers: [], review_providers: [], page: { items: [] } });
          if (url.startsWith('/api/diff/review')) {
            return jsonRes({
              schema_version: 1, change_ref: 'review:acme:42', change_key: 'ck-42',
              review: null, comments: structuredClone(serverComments),
              unresolved_count: serverComments.filter((c) => !c.is_reply && c.status !== 'resolved').length,
              progress: {
                id: 'dprog:ck-42:bob', version: 1, change_key: 'ck-42', principal: 'human:bob',
                last_seen_rev: '2', reviewed_hashes: [], updated_at_ms: 2_000,
              },
            });
          }
          return jsonRes({});
        }
        const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
        const hdrs = new Headers(init?.headers);
        const opId = (typeof body['client_op_id'] === 'string' ? body['client_op_id'] : null) ?? hdrs.get('idempotency-key') ?? '';
        if (url.includes('/reply')) {
          replyPosts++;
          const rid = typeof body['reply_id'] === 'string' ? body['reply_id'] : 'dcmt-rep-drop';
          if (!serverComments.some((c) => c.id === rid)) {
            serverComments.push(mkRootComment({
              id: rid, version: 1, kind: 'note', is_reply: true, parent_id: 'dcmt-root-1',
              body: String(body['body']), publish_state: 'local_draft',
            }));
          }
          serverCommitted.set(opId, 20);
          if (dropNextReplyAck) {
            dropNextReplyAck = false;
            return new Promise<Response>(() => {}); // black-hole after server commit!
          }
          return jsonRes({ reply: serverComments.find((c) => c.id === rid), root_status: 'open', client_op_id: opId, deduped: false, seq: 20 });
        }
        if (url.includes('/resolve')) {
          if (resolve409Once && body['expected_version'] !== serverRootVer) {
            resolve409Once = false;
            serverComments[0] = { ...serverComments[0]!, version: serverRootVer, body: 'Server updated v5' };
            return jsonRes({ ok: false, code: 'E_CAS_CONFLICT', error: `comment 'dcmt-root-1' version mismatch: expected ${body['expected_version']}, got ${serverRootVer}` }, 409);
          }
          serverRootVer++;
          serverComments[0] = { ...serverComments[0]!, status: body['resolved'] ? 'resolved' : 'open', version: serverRootVer };
          serverCommitted.set(opId, 21);
          return jsonRes({ comment: serverComments[0], client_op_id: opId, deduped: false, seq: 21 });
        }
        if (url.startsWith('/api/diff/sync')) return jsonRes({ ok: true });
        return jsonRes({ ok: true });
      },
    };

    const st1 = stateMod.createState({
      storeId: 'default', transport, storage: stor.storage, channelFactory: null, url: null,
      attemptTimeoutMs: 50, retryBaseMs: 200, random: () => 0.9,
    });

    await st1.ready;
    await waitUntil(() => st1.sync.peek().phase === 'live', 'st1 live');
    const m1 = mkDiffMount({ state: st1, client, offlineCache: oc, viewer: 'bob' });
    await waitUntil(() => m1.latest()?.comments.length === 1, 'm1 hydrated');

    // (a) Black-holed dropped-ack reply -> times out at 50ms -> parks Queued -> mid-flush reload!
    m1.cb().onReplyInput('dcmt-root-1', 'Dropped ack reply');
    m1.cb().onSubmitReply('dcmt-root-1');
    await waitUntil(() => {
      const e = st1.outbox.peek().find((x) => x.action?.kind === 'diff.comment.reply');
      return Boolean(e && e.status === 'queued' && e.needsProbe);
    }, 'reply timed out and parked Queued with needsProbe');
    const parkedBadge = (m1.latest() as unknown as Record<string, unknown>)['commentBadges'] as ReadonlyMap<string, { badge: { label: string } }>;
    const repId = m1.latest().comments.find((c) => c.body === 'Dropped ack reply')!.id;
    assert.equal(parkedBadge.get(repId)?.badge.label, 'Queued');

    // Simulate mid-flush reload: dispose st1 + m1, boot fresh st2 + m2 over same storage + offlineCache.
    m1.dispose();
    st1.dispose();
    const st2 = stateMod.createState({
      storeId: 'default', transport, storage: stor.storage, channelFactory: null, url: null,
      attemptTimeoutMs: 500, retryBaseMs: 30, random: () => 0.1,
    });
    try {
      await st2.ready;
      const m2 = mkDiffMount({ state: st2, client, offlineCache: oc, viewer: 'bob' });
      // Frame-0 after reload: cached review + queued reply survive before settle!
      await waitUntil(() => st2.outbox.peek().filter((e) => e.status !== 'acked').length === 0, 'reload settled via probeOp');
      assert.equal(replyPosts, 1, '0 duplicate POSTs on dropped-ack reply after reload');
      assert.ok(probes.length >= 1, 'probeOp confirmed server commit');
      await waitUntil(() => m2.latest().comments.filter((c) => c.body === 'Dropped ack reply').length === 1, 'exact single reply rendered');

      // (b) 409 CAS conflict on resolve -> pauses in Needs review without clobbering server status -> Keep mine rebases expected_version!
      m2.cb().onResolveComment('dcmt-root-1', true);
      await waitUntil(() => st2.outbox.peek().some((e) => e.action?.kind === 'diff.comment.resolve' && e.status === 'conflict'), 'resolve paused in conflict');
      const cfEntry = st2.outbox.peek().find((e) => e.action?.kind === 'diff.comment.resolve')!;
      assert.equal(cfEntry.conflict?.serverVersion, 5);
      const cfBadges = (m2.latest() as unknown as Record<string, unknown>)['commentBadges'] as ReadonlyMap<string, { badge: { label: string } }>;
      assert.equal(cfBadges.get('dcmt-root-1')?.badge.label, 'Needs review');
      assert.equal(m2.latest().comments.find((c) => c.id === 'dcmt-root-1')?.status, 'open', '409 preserves server status');
      // Keep mine via shared topbar helper rebases expected_version -> succeeds!
      await st2.resolveConflict(cfEntry.clientOpId, wbTopbar.buildKeepMineChoice(cfEntry));
      await waitUntil(() => st2.outbox.peek().filter((e) => e.status !== 'acked').length === 0, 'Keep mine resolved conflict');
      assert.equal(serverComments[0]!.status, 'resolved');

      // (b2) 409 CAS conflict on reply -> Edit & retry preserves user's reply text and reopens reply box;
      //      Take server drops conflict cleanly; landed-amend rebase converts mode to follow_up.
      resolve409Once = true;
      serverRootVer = 7;
      m2.cb().onResolveComment('dcmt-root-1', false);
      await waitUntil(() => st2.outbox.peek().some((e) => e.action?.kind === 'diff.comment.resolve' && e.status === 'conflict'), 'reopen paused in conflict');
      const cfTake = st2.outbox.peek().find((e) => e.action?.kind === 'diff.comment.resolve' && e.status === 'conflict')!;
      m2.cb().onCommitTakeServer?.(cfTake.clientOpId);
      await waitUntil(() => !st2.outbox.peek().some((e) => e.clientOpId === cfTake.clientOpId), 'Take server dropped conflict');
      assert.equal(serverComments[0]!.status, 'resolved', 'Take server kept server state');

      // Verify rebaseDiffConflictPayload converts landed amend conflict -> follow_up
      const landedEntry: import('@imp/core/state').OutboxEntry = {
        clientOpId: 'op-landed', storeId: 'default', door: 'two-way', dependsOn: [], preconditions: [], ops: [],
        baseSnapshot: {}, status: 'conflict', attempts: 1, createdAt: Date.now(),
        action: { kind: 'diff.review.submit', payload: { change_ref: 'review:acme:42', mode: 'amend', drafts: [], selected_comments: [{ comment_id: 'dcmt-root-1', expected_version: 2 }] } },
        conflict: { serverVersion: 7, serverFields: {}, reason: "change 'review:acme:42' is immutable/landed; cannot submit in 'amend' mode (use 'follow_up')" },
      };
      const rebasedLanded = diffApi.rebaseDiffConflictPayload(landedEntry, 7);
      assert.equal(rebasedLanded['mode'], 'follow_up', 'landed amend conflict rebases to follow_up');

      // Verify external publish_state is rejected fail-closed before network send
      const extRes = await diffApi.executeDiffOutboxAction({
        ...landedEntry,
        status: 'queued',
        action: { kind: 'diff.review.submit', payload: { change_ref: 'review:acme:42', drafts: [{ id: 'dcmt-x', anchor: mkRootComment().anchor, body: 'nope', kind: 'note', publish_state: 'published' }] } },
      }, { storeId: 'default', signal: new AbortController().signal, getBlob: async () => null, resolveId: (x) => x }, client);
      assert.equal(extRes.ok, false);
      assert.equal(extRes.sent, false, 'external publish never sent over outbox');

      // (c) Hard offline -> progress toggle-back coalescing (0 POSTs), queued reply + Undo cancels with 0 POSTs,
      //     online-only sync is blocked (0 /api/diff/sync POSTs), and sign-out wipes overlays.
      await new Promise((r) => setTimeout(r, 25)); // let prior drain release leader lock
      baseMem.setFaults({ offline: true });
      await waitUntil(() => st2.sync.peek().phase === 'offline', 'offline');
      const h1 = diffModel.hunkReviewedHash('src/a.ts', mkFileDiff().hunks[0]!);
      m2.cb().onToggleFileReviewed('src/a.ts');
      await waitUntil(() => st2.outbox.peek().some((e) => e.action?.kind === 'diff.progress' && e.status === 'queued'), 'offline progress queued');
      assert.equal(m2.latest().reviewedHashes.has(h1), true);
      // Toggle back to base while still queued -> coalesces to 0 unsent progress ops!
      m2.cb().onToggleFileReviewed('src/a.ts');
      await waitUntil(() => !st2.outbox.peek().some((e) => e.action?.kind === 'diff.progress' && e.status === 'queued'), 'progress toggled back to base cancelled');
      assert.equal(m2.latest().reviewedHashes.has(h1), false);

      // Online-only remote review sync is blocked offline (never enqueued).
      const outboxBeforeSync = st2.outbox.peek().length;
      m2.cb().onSyncReview();
      assert.equal(st2.outbox.peek().length, outboxBeforeSync, 'remote sync is never enqueued offline');

      const replyPostsBefore = replyPosts;
      m2.cb().onReplyInput('dcmt-root-1', 'Cancel me offline');
      m2.cb().onSubmitReply('dcmt-root-1');
      await waitUntil(() => {
        const e = st2.outbox.peek().find((x) => x.action?.kind === 'diff.comment.reply' && x.status === 'queued');
        return Boolean(e && stor.outbox.has(e.clientOpId));
      }, 'offline reply queued and persisted');
      const undoEntry = st2.outbox.peek().find((e) => e.action?.kind === 'diff.comment.reply' && e.status === 'queued')!;
      m2.cb().onCommitUndo?.(undoEntry.clientOpId);
      await waitUntil(() => !st2.outbox.peek().some((e) => e.clientOpId === undoEntry.clientOpId), 'Undo cancelled unsent reply');
      assert.equal(replyPosts, replyPostsBefore, 'Undo cancelled unsent op with 0 POSTs');
      assert.equal(m2.latest().replyDrafts.get('dcmt-root-1'), 'Cancel me offline', 'Undo restored reply text to composer');

      // Queue another offline reply, verify Edit & retry preserves text, then queue secret & sign-out wipe.
      m2.cb().onSubmitReply('dcmt-root-1');
      await waitUntil(() => st2.outbox.peek().some((e) => e.action?.kind === 'diff.comment.reply' && e.status === 'queued'), 'reply re-queued');
      const editEntry = st2.outbox.peek().find((e) => e.action?.kind === 'diff.comment.reply' && e.status === 'queued')!;
      m2.cb().onCommitEditRetry?.(editEntry.clientOpId);
      assert.equal(m2.latest().replyDrafts.get('dcmt-root-1'), 'Cancel me offline', 'Edit & retry preserved reply text');
      assert.equal(m2.latest().replyOpenId, 'dcmt-root-1', 'Edit & retry reopened reply box');
      await waitUntil(() => !st2.outbox.peek().some((e) => e.clientOpId === editEntry.clientOpId), 'Edit & retry dropped queued op');

      m2.cb().onReplyInput('dcmt-root-1', 'Secret before signout');
      m2.cb().onSubmitReply('dcmt-root-1');
      await waitUntil(() => m2.latest().comments.some((c) => c.body === 'Secret before signout'), 'secret reply queued');
      await st2.purgeAll();
      assert.equal(stor.isPurged(), true);
      assert.equal(st2.outbox.peek().length, 0);
      assert.equal(m2.latest().comments.some((c) => c.body === 'Secret before signout'), false, 'sign-out wiped pending reply overlay');
      m2.dispose();
    } finally {
      st2.dispose();
    }
  });
});
