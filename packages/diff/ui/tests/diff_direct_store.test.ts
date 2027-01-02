// Unit tests for packages/diff/ui Direct-Store (Option B 6-primitive) adapter.
import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..', '..');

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
  (globalThis as Record<string, unknown>)['HTMLElement'] = class {};
}

const { createImpClient } = await import('@imp/core/host/client');
const { createDiffApi } = await import('../diff_api.ts');
const { executeDiffOutboxAction } = await import('../diff_types.ts');

function jsonRes(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

describe('diff Direct-Store adapter (Option B)', () => {
  it('joins a large result sent as diff.result_part commands, including text split mid-character', async () => {
    const full = { schema_version: 1, change_ref: 'git:HEAD', snapshot_hash: 'h1', title: 'é'.repeat(5), files: [] };
    const bytes = Buffer.from(JSON.stringify(full));
    const cut = bytes.indexOf(0xc3) + 1; // between the two bytes of the first "é"
    const chunks = [bytes.subarray(0, cut), bytes.subarray(cut)];
    const asked: unknown[] = [];
    const client = createImpClient({
      fetch: async (_input, init) => {
        const node = JSON.parse(String(init?.body)).ops[0].PutNode;
        let result: unknown = { result_parts: 2, result_id: 'sha-1' };
        if (node.body.op === 'diff.result_part') {
          asked.push(node.body.params);
          result = { data: chunks[node.body.params.index]!.toString('base64') };
        }
        return jsonRes({ head_seq: 1, nodes: [{ id: node.id, tags: ['agent_command', 'status:succeeded'], body: { result }, version: 2, updated_at: 1 }] });
      },
    });
    const g = globalThis as Record<string, unknown>;
    g['__impDirectStoreConfig'] = { stores: [{ id: 'main', url: 'http://127.0.0.1:7710' }], activeStoreId: 'main' };
    try {
      const snap = await createDiffApi(client, () => 'main', {}).getSnapshot('git:HEAD', '', '', 'workspace', new AbortController().signal);
      assert.equal((snap as { title: string }).title, 'ééééé');
      assert.deepEqual(asked, [{ result_id: 'sha-1', index: 0 }, { result_id: 'sha-1', index: 1 }]);
    } finally {
      delete g['__impDirectStoreConfig'];
    }
  });

  it('routes createDiffApi reads/mutations via agent_command, tasks via Store Snapshot, and blobs via /api/v1/blobs', async () => {
    const calls: Array<{ url: string; raw: string; body: unknown }> = [];
    const client = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        const raw = typeof init?.body === 'string' ? init.body : '';
        const b = raw ? JSON.parse(raw) : null;
        calls.push({ url: u, raw, body: b });
        if (u === 'http://127.0.0.1:7710/api/v1/commit') {
          const putNode = b.ops?.[0]?.PutNode;
          const op = putNode?.body?.op;
          assert.ok(
            b.ops.some((o: { PutEdge?: { dst?: string; kind?: string } }) => o.PutEdge?.kind === 'assigned_to' && o.PutEdge.dst === 'agent:lead'),
            `${op} is addressed to the lead`,
          );
          let result: unknown = {};
          if (op === 'diff.changes') result = { schema_version: 1, providers: [], page: { items: [{ change_ref: 'git:HEAD', title: 'Test' }] } };
          else if (op === 'diff.snapshot') result = { schema_version: 1, change_ref: 'git:HEAD', snapshot_hash: 'h1', files: [] };
          else if (op === 'diff.progress') result = { change_key: 'ck-1', reviewed_hashes: ['abc'], version: 2 };
          return jsonRes({
            head_seq: 91,
            nodes: [{ id: putNode.id, tags: ['agent_command', 'status:succeeded'], body: { result }, version: 2, updated_at: 100 }],
          });
        }
        if (u === 'http://127.0.0.1:7710/api/v1/read') {
          assert.equal(b.op, 'read', 'POST /api/v1/read MUST carry op: "read"');
          if (b.read?.Snapshot) {
            assert.equal(b.read.Snapshot.reads[1]?.Edges?.dst, 'node:task-42', 'Edges.dst MUST carry node: Handle prefix');
            return jsonRes({
              result: {
                Snapshot: {
                  seq: 91,
                  results: [
                    { Node: { id: 'task-42', tags: ['task'], body: { status: 'in_progress', title: 'Fix diff' }, version: 1, updated_at: 100 } },
                    { Edges: [{ src: 'agent:worker1', dst: 'node:task-42', kind: 'working_on', created_at: 100 }] },
                  ],
                },
              },
            });
          }
          return jsonRes({ result: { Node: null } });
        }
        if (u.startsWith('http://127.0.0.1:7710/api/v1/blobs/')) {
          return new Response(new Uint8Array([1, 2, 3]), { status: 200, headers: { 'content-type': 'image/png' } });
        }
        return jsonRes({ error: `unexpected ${u}` }, 500);
      },
    });

    (globalThis as Record<string, unknown>)['__impDirectStoreConfig'] = {
      stores: [{ id: 'main', url: 'http://127.0.0.1:7710' }],
      activeStoreId: 'main',
    };
    try {
      const api = createDiffApi(client, () => 'main', {});
      const sig = new AbortController().signal;
      const changes = await api.listChanges('workspace', 20, false, sig);
      assert.equal((changes as { page: { items: unknown[] } }).page.items.length, 1);

      const snap = await api.getSnapshot('git:HEAD', '', '', 'workspace', sig);
      assert.equal((snap as { snapshot_hash: string }).snapshot_hash, 'h1');

      const prog = await api.saveProgress({ change_ref: 'git:HEAD', add_reviewed_hashes: ['abc'] }, sig, 'op-prog-1');
      assert.equal(prog.version, 2);

      const tasksMap = new Map();
      const changed = await api.fetchTasks(['task-42'], tasksMap, sig);
      assert.equal(changed, true);
      assert.equal(tasksMap.get('task-42')?.assignee, 'agent:worker1');

      const origCreateObj = URL.createObjectURL;
      URL.createObjectURL = () => 'blob:direct-store-test';
      try {
        const blobUrl = await api.fetchBlob('blob:deadbeef', sig);
        assert.equal(blobUrl, 'blob:direct-store-test');
      } finally {
        URL.createObjectURL = origCreateObj;
      }

      // Outbox action commit + delayed client_op_id byte-identical retry + 401/403/409 mapping
      const fixedOutboxEntry = {
        clientOpId: 'op-diff-outbox-1',
        createdAt: 1_700_000_000_000,
        action: { kind: 'diff.progress', payload: { change_ref: 'git:HEAD', add_reviewed_hashes: ['abc'] } },
        ops: [],
        preconditions: [],
      } as unknown as Parameters<typeof executeDiffOutboxAction>[0];
      const outOk = await executeDiffOutboxAction(
        fixedOutboxEntry,
        { storeId: 'main', signal: sig, getBlob: async () => null, resolveId: (id) => id },
        client,
      );
      assert.equal(outOk.ok, true);
      if (outOk.ok) assert.equal(outOk.headSeq, 91);
      await new Promise((r) => setTimeout(r, 8));
      const outRetry = await executeDiffOutboxAction(
        fixedOutboxEntry,
        { storeId: 'main', signal: sig, getBlob: async () => null, resolveId: (id) => id },
        client,
      );
      assert.equal(outRetry.ok, true);
      const retryBodies = calls.filter((c) => c.url.endsWith('/api/v1/commit') && (c.body as { client_op_id?: string })?.client_op_id === 'op-diff-outbox-1').map((c) => c.raw);
      assert.equal(retryBodies.length, 2);
      assert.equal(retryBodies[0], retryBodies[1], 'delayed client_op_id retry MUST be byte-identical');

      for (const [status, code, expectedKind] of [
        [401, 'E_UNAUTHORIZED', 'auth_required'],
        [403, 'E_PERMISSION_DENIED', 'permission'],
        [409, 'E_CAS_CONFLICT', 'precondition'],
      ] as const) {
        const errClient = createImpClient({
          fetch: async () => jsonRes({ error: `err ${status}`, code, server_version: 5 }, status),
        });
        const resErr = await executeDiffOutboxAction(
          {
            clientOpId: `op-diff-err-${status}`,
            createdAt: Date.now(),
            action: { kind: 'diff.comment.resolve', payload: { comment_id: 'c1', resolved: true, expected_version: 4 } },
            ops: [],
            preconditions: [],
          } as unknown as Parameters<typeof executeDiffOutboxAction>[0],
          { storeId: 'main', signal: sig, getBlob: async () => null, resolveId: (id) => id },
          errClient,
        );
        assert.equal(resErr.ok, false);
        if (!resErr.ok) assert.equal(resErr.kind, expectedKind);
      }

      // Unknown storeId fails closed + relative baseUrl '/imp' does not double-prefix
      const { resolveDiffStoreBase } = await import('../diff_direct_store.ts');
      const relClient = createImpClient({ baseUrl: '/imp', fetch: async () => jsonRes({}) });
      assert.equal(resolveDiffStoreBase({ stores: [{ id: 'main', url: '/stores/main' }], activeStoreId: 'main' }, relClient, 'main'), '/stores/main');
      assert.throws(() => resolveDiffStoreBase({ stores: [{ id: 'main', url: '/stores/main' }] }, relClient, 'missing'), (err: unknown) => (err as { status?: number }).status === 404);

      assert.equal(calls.some((c) => c.url.includes('/api/diff/') || c.url.includes('/api/tasks/')), false);
      api.dispose();
    } finally {
      delete (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
    }
  });

  it('dispatches diff.snapshot_capture via captureSnapshot & pre-review outbox and preserves diff_media_render exports', async () => {
    const cmds: Array<{ op: string; door: string; params: Record<string, unknown> }> = [];
    let failCapture = false;
    const client = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        const b = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        if (u === 'http://127.0.0.1:7710/api/v1/commit') {
          const putNode = ((b['ops'] as Array<{ PutNode: { id: string; body: Record<string, unknown> } }>)[0]!).PutNode;
          const op = String(putNode.body['op']);
          cmds.push({ op, door: String(putNode.body['door']), params: (putNode.body['params'] as Record<string, unknown>) ?? {} });
          if (op === 'diff.snapshot_capture' && failCapture) {
            return jsonRes({ error: 'snapshot busy', code: 'E_SNAPSHOT_BUSY' }, 503);
          }
          const result = op === 'diff.snapshot_capture'
            ? { snapshot_hash: 'snap-cap-1', label: (putNode.body['params'] as Record<string, unknown>)['label'] }
            : { ok: true };
          return jsonRes({
            head_seq: 95,
            nodes: [{ id: putNode.id, tags: ['agent_command', 'status:succeeded'], body: { result }, version: 2, updated_at: 200 }],
          });
        }
        return jsonRes({ error: `unexpected ${u}` }, 500);
      },
    });
    const cfg = { stores: [{ id: 'main', url: 'http://127.0.0.1:7710' }], activeStoreId: 'main' };
    (globalThis as Record<string, unknown>)['__impDirectStoreConfig'] = cfg;
    try {
      const api = createDiffApi(client, () => 'main', {});
      const sig = new AbortController().signal;
      const cap = await api.captureSnapshot('git:HEAD', 'before-edit', sig);
      assert.deepEqual(cap, { snapshot_hash: 'snap-cap-1', label: 'before-edit' });
      assert.deepEqual(cmds.at(-1), {
        op: 'diff.snapshot_capture',
        door: 'two_way',
        params: { change_ref: 'git:HEAD', label: 'before-edit' },
      });

      // Direct captureSnapshot propagates backend failure.
      failCapture = true;
      await assert.rejects(() => api.captureSnapshot('git:HEAD', 'retry', sig), /snapshot busy|503/);

      // Pre-review executeDiffOutboxDirect still attempts diff.snapshot_capture and proceeds best-effort on failure.
      const { executeDiffOutboxDirect } = await import('../diff_direct_store.ts');
      cmds.length = 0;
      const out = await executeDiffOutboxDirect(
        { clientOpId: 'op-rev-1', createdAt: 1_700_000_000_000 } as Parameters<typeof executeDiffOutboxDirect>[0],
        { storeId: 'main', signal: sig, getBlob: async () => null, resolveId: (id) => id },
        client,
        cfg,
        '/api/diff/reviews',
        { change_ref: 'git:HEAD', verdict: 'approve' },
        'git:HEAD',
      );
      assert.equal(out.ok, true);
      assert.deepEqual(cmds.map((c) => c.op), ['diff.snapshot_capture', 'diff.reviews']);
      assert.deepEqual(cmds[0]?.params, { change_ref: 'git:HEAD', label: 'pre-review' });
      api.dispose();
    } finally {
      delete (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
    }

    // Verify diff_media_render.ts entrypoint re-export parity and basic DOM rendering.
    const [mediaMod, reviewMod] = await Promise.all([
      import('../diff_media_render.ts'),
      import('../diff_review_render.ts'),
    ]);
    for (const key of ['DiffPickerDom', 'mkCallout', 'mkStateCard', 'renderBinaryOrImage', 'renderVisualChecks', 'syncCoverageMeter'] as const) {
      assert.equal(mediaMod[key], reviewMod[key]);
    }
    const mkFake = (tag: string) => {
      const attrs = new Map<string, string>();
      const children: unknown[] = [];
      return {
        tagName: tag.toUpperCase(),
        className: '',
        title: '',
        textContent: '',
        hidden: false,
        dataset: {} as Record<string, string>,
        children,
        getAttribute: (k: string) => attrs.get(k) ?? null,
        setAttribute: (k: string, v: string) => { attrs.set(k, v); },
        removeAttribute: (k: string) => { attrs.delete(k); },
        appendChild: (c: unknown) => { children.push(c); return c; },
      };
    };
    const doc = { createElement: mkFake } as unknown as Document;
    const action = mkFake('imp-button');
    const sc = mediaMod.mkStateCard(doc, 'offline', 'Offline', 'Reconnect to retry', action as unknown as HTMLElement);
    assert.equal(sc.getAttribute('kind'), 'offline');
    assert.equal(sc.getAttribute('description'), 'Reconnect to retry');
    assert.equal(action.dataset['slot'], 'actions');
    const co = mediaMod.mkCallout(doc, 'warning', 'Stale', 'Refresh snapshot');
    assert.equal(co.getAttribute('tone'), 'warning');
    assert.equal((co as unknown as { children: Array<{ textContent: string }> }).children[0]?.textContent, 'Refresh snapshot');
    const meter = mkFake('imp-meter');
    const lbl = mkFake('span');
    type SyncArgs = Parameters<typeof mediaMod.syncCoverageMeter>;
    mediaMod.syncCoverageMeter(
      meter as unknown as SyncArgs[0],
      lbl as unknown as SyncArgs[1],
      { tour: null } as unknown as SyncArgs[2],
    );
    assert.equal(meter.hidden, true);
    assert.equal(lbl.hidden, true);
    mediaMod.syncCoverageMeter(
      meter as unknown as SyncArgs[0],
      lbl as unknown as SyncArgs[1],
      {
        tour: {
          coverage: { total_hunks: 3, total_file_only: 1, covered_hunks: 3, covered_file_only: 1, uncovered_hunks: [], uncovered_file_only: [], verified: true },
        },
      } as unknown as SyncArgs[2],
    );
    assert.equal(meter.hidden, false);
    assert.equal(meter.getAttribute('max'), '4');
  });
});
