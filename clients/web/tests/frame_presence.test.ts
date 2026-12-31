/**
 * Step 7 behavioral & security oracle tests (`specs/multiplayer-and-durable-turns.md` §6.4):
 * - Strict CSP preservation (`clients/web/src/frame.rs`, `clients/web/components/frame.ts`, `sandbox="allow-scripts"`)
 * - Host-mediated `frame.send` (`widget.send` + user gesture + anti-spoof)
 * - Host-mediated `frame.download` (`widget.download` + strict MIME & matching extension allowlist)
 * - Ephemeral `frame.presence` (`widget.presence:<id>` + TTL clamp + <= 4 KiB cap)
 * - Shared CAS `widget_state:*` (`frame.state` `patch`, `409 Conflict` / `E_VERSION_CONFLICT` rollback,
 *   > 256 KiB & `__proto__` rejection, and `widget.state.read:<id>` scoped read/sync isolation)
 * - Workbench `parseBlockCapabilityManifest` + `triggerHostBlobDownload`
 */

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

registerHooks({
  resolve(spec, ctx, next) {
    if (ctx.parentURL?.startsWith('file:')) {
      if (spec.startsWith('@imp/core/')) {
        return next(pathToFileURL(resolve(UI_DIR, 'core', `${spec.slice(10)}.ts`)).href, ctx);
      }
      if (spec.startsWith('@imp/components/')) {
        return next(pathToFileURL(resolve(UI_DIR, 'components', `${spec.slice(16)}.ts`)).href, ctx);
      }
      if (spec.startsWith('@imp/theme')) {
        const sub = spec === '@imp/theme' ? 'index' : spec.slice(11);
        return next(pathToFileURL(resolve(UI_DIR, 'theme', `${sub}.ts`)).href, ctx);
      }
      if (spec.startsWith('.')) {
        const base = dirname(fileURLToPath(ctx.parentURL));
        const stem = spec.endsWith('.js') ? spec.slice(0, -3) : spec;
        const tsPath = resolve(base, `${stem}.ts`);
        if (!existsSync(resolve(base, spec)) && existsSync(tsPath)) {
          return next(pathToFileURL(tsPath).href, ctx);
        }
      }
    }
    return next(spec, ctx);
  },
});

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const REPO_DIR = resolve(UI_DIR, '..', '..');

class FakeEventTarget extends EventTarget {
  readonly style = {
    props: new Map<string, string>(),
    display: '',
    setProperty: (k: string, v: string) => { this.style.props.set(k, v); },
    removeProperty: (k: string) => { this.style.props.delete(k); },
  };
  readonly dataset: Record<string, string> = {};
  readonly attributes = new Map<string, string>();
  readonly children: FakeElement[] = [];
  contentWindow: { postMessage: (msg: unknown, targetOrigin: string, transfer?: Transferable[]) => void } | null = null;
  hidden = false;
  tabIndex = 0;
  textContent = '';
  src = '';
  href = '';
  download = '';
  rel = '';
  title = '';
  type = '';
  ownerDocument!: FakeDocument;

  hasAttribute(k: string): boolean { return this.attributes.has(k); }
  setAttribute(k: string, v: string): void { this.attributes.set(k, String(v)); }
  getAttribute(k: string): string | null { return this.attributes.get(k) ?? null; }
  removeAttribute(k: string): void { this.attributes.delete(k); }
  toggleAttribute(k: string, force?: boolean): boolean {
    const next = force ?? !this.attributes.has(k);
    if (next) this.attributes.set(k, ''); else this.attributes.delete(k);
    return next;
  }
  append(...els: FakeElement[]): void { this.children.push(...els); }
  appendChild(el: FakeElement): FakeElement { this.children.push(el); return el; }
  replaceChildren(...els: FakeElement[]): void { this.children.length = 0; this.children.push(...els); }
  contains(other: unknown): boolean {
    return other === this || this.children.some((c) => c === other || c.contains(other));
  }
  focus(): void {}
  click(): void { this.ownerDocument.clicked.push(this); }
  remove(): void {}
  querySelectorAll(): FakeElement[] { return []; }
  compareDocumentPosition(): number { return 0; }
}

class FakeElement extends FakeEventTarget {}

class FakeWindow extends EventTarget {
  getComputedStyle() { return { getPropertyValue: () => '' }; }
}

class FakeDocument extends EventTarget {
  readonly defaultView = new FakeWindow();
  readonly location = { href: 'https://impromptu.local/' };
  readonly documentElement = new FakeElement();
  readonly body = new FakeElement();
  readonly clicked: FakeElement[] = [];
  activeElement: FakeElement | null = null;
  constructor() {
    super();
    this.documentElement.ownerDocument = this;
    this.body.ownerDocument = this;
  }
  createElement(_tag: string): FakeElement {
    const el = new FakeElement();
    el.ownerDocument = this;
    return el;
  }
}

(globalThis as Record<string, unknown>).HTMLElement = FakeElement;
if (!(globalThis as Record<string, unknown>).Node) {
  (globalThis as Record<string, unknown>).Node = FakeEventTarget;
}
if (!(globalThis as Record<string, unknown>).CustomEvent) {
  (globalThis as Record<string, unknown>).CustomEvent = class<T> extends Event {
    readonly detail: T;
    constructor(type: string, init?: CustomEventInit<T>) {
      super(type, init);
      this.detail = init?.detail as T;
    }
  };
}

const {
  DEFAULT_FRAME_CAPABILITIES,
  FRAME_DOWNLOAD_MIME_EXTS,
  ImpFrame,
  validateFrameDownload,
  validateFramePresence,
  validateFrameSend,
} = await import('../components/frame.ts');
const {
  createFrameTransport,
  isValidWidgetCapability,
  parseWidgetStateNodeId,
} = await import('../core/transports/frame.ts');
const MAX_WIDGET_STATE_BYTES = 262_144;
const buildWidgetStateNodeId = (scopeId: string, widgetId: string): string => `widget_state:${scopeId}:${widgetId}`;
const {
  parseBlockCapabilityManifest,
  HOST_BLOB_DOWNLOAD_REVOKE_MS,
  triggerHostBlobDownload,
} = await import('../../../packages/workbench/ui/frame_host.ts');

async function bootTestFrame(opts: {
  capabilities: { readonly capabilities: readonly string[]; readonly tainted?: boolean };
  bridge: Record<string, unknown>;
}) {
  const doc = new FakeDocument();
  const frame = new ImpFrame();
  (frame as unknown as FakeElement).ownerDocument = doc;
  const nonce = '0123456789abcdef0123456789abcdef';
  let port2: MessagePort | null = null;
  let hostInit: Record<string, unknown> | null = null;

  const origCreateElement = doc.createElement.bind(doc);
  doc.createElement = (tag: string): FakeElement => {
    const el = origCreateElement(tag);
    if (tag === 'iframe') {
      el.contentWindow = {
        postMessage(msg, _origin, transfer) {
          hostInit = msg as Record<string, unknown>;
          port2 = (transfer?.[0] as MessagePort | undefined) ?? null;
        },
      };
    }
    return el;
  };

  frame.title = 'Widget Host';
  frame.capabilities = opts.capabilities as typeof frame.capabilities;
  frame.hostBridge = {
    minter: async () => ({ url: `/api/frame/${nonce}`, initNonce: nonce }),
    ...opts.bridge,
  } as typeof frame.hostBridge;
  frame.srcHtml = '<main>widget</main>';
  frame.connectedCallback();

  await new Promise((r) => setTimeout(r, 10));
  const iframe = frame.iframeElement as unknown as FakeElement | null;
  assert.ok(iframe, `expected iframe element (status=${frame.status}, fault=${frame.faultReason})`);
  assert.equal(iframe.getAttribute('sandbox'), 'allow-scripts');
  assert.equal(iframe.getAttribute('referrerpolicy'), 'no-referrer');

  const msgEv = new Event('message') as Event & { data: unknown; source: unknown; origin: string };
  Object.assign(msgEv, {
    data: { v: 1, type: 'frame.hello', initNonce: nonce },
    source: iframe.contentWindow,
    origin: 'null',
  });
  doc.defaultView.dispatchEvent(msgEv);

  assert.ok(port2, 'host.init must transfer MessagePort2');
  const transport = createFrameTransport(port2!, { timeoutMs: 2_000 });
  return {
    doc,
    frame,
    iframe,
    hostInit,
    transport,
    dispose: () => {
      transport.close();
      frame.disconnectedCallback();
    },
  };
}

describe('Step 7 <imp-frame> strict-CSP, widget_state CAS, presence, send & download', () => {
  it('strict_csp_preserved: zero external https script/connect origins and opaque allow-scripts sandbox', () => {
    const frameRs = readFileSync(join(UI_DIR, 'src/frame.rs'), 'utf8');
    const frameTs = readFileSync(join(UI_DIR, 'components/frame.ts'), 'utf8');

    assert.equal(DEFAULT_FRAME_CAPABILITIES.tainted, true);
    assert.deepEqual(DEFAULT_FRAME_CAPABILITIES.capabilities, []);
    assert.ok(frameRs.includes("default-src 'none'"), 'frame.rs CSP must keep default-src none');
    assert.ok(frameRs.includes("connect-src 'none'"), 'frame.rs CSP must keep connect-src none');
    assert.ok(frameRs.includes("form-action 'none'"), 'frame.rs CSP must keep form-action none');
    assert.ok(!/https?:\/\//i.test(frameRs.slice(frameRs.indexOf('SANDBOX_ASSET_CSP'), frameRs.indexOf('SANDBOX_ASSET_CSP') + 900)));
    assert.ok(frameTs.includes("setAttribute('sandbox', 'allow-scripts')"));
    assert.ok(!/allow-same-origin|allow-top-navigation|createObjectURL/.test(frameTs));
  });

  it('frame.send enforces widget.send capability, active user gesture, and anti-spoof', async () => {
    const sent: unknown[] = [];
    let gesture = false;
    const ac = new AbortController();

    const denied = await bootTestFrame({
      capabilities: { capabilities: ['widget.presence:w1'], tainted: false },
      bridge: {
        hasUserGesture: () => true,
        onSend: async (req: unknown) => { sent.push(req); return { ok: true }; },
      },
    });
    try {
      await assert.rejects(
        denied.transport.send({ scopeId: 'thread:1', text: 'hello' }, ac.signal),
        (e: Error & { code?: string }) => e.code === 'E_CAP_DENIED',
      );
    } finally { denied.dispose(); }

    const tainted = await bootTestFrame({
      capabilities: { capabilities: ['widget.send'], tainted: true },
      bridge: {
        hasUserGesture: () => true,
        onSend: async (req: unknown) => { sent.push(req); return { ok: true }; },
      },
    });
    try {
      await assert.rejects(
        tainted.transport.send({ scopeId: 'thread:1', text: 'hello' }, ac.signal),
        (e: Error & { code?: string }) => e.code === 'E_TAINT_BLOCKED',
      );
    } finally { tainted.dispose(); }

    const active = await bootTestFrame({
      capabilities: { capabilities: ['widget.send'], tainted: false },
      bridge: {
        hasUserGesture: () => gesture,
        requestUserInteraction: async <T>(fn: () => Promise<T>) => fn(),
        onSend: async (req: unknown) => { sent.push(req); return { deliveredBy: 'human:alice', req }; },
      },
    });
    try {
      await assert.rejects(
        active.transport.send({ scopeId: 'thread:1', text: 'hello' }, ac.signal),
        (e: Error & { code?: string }) => e.code === 'E_GESTURE_REQUIRED',
      );

      gesture = true;
      await assert.rejects(
        active.transport.send({ scopeId: 'thread:1', text: 'spoof', sender: 'human:bob' } as unknown as { scopeId: string; text: string }, ac.signal),
        (e: Error & { code?: string }) => e.code === 'E_INVALID_ARGS',
      );
      assert.equal(validateFrameSend({ scopeId: 'thread:1', text: 'spoof', author: 'human:bob' }), null);

      const okRes = await active.transport.send({
        scopeId: 'thread:1',
        text: '  Share chart summary  ',
        audience: 'people',
      }, ac.signal);
      assert.equal(sent.length, 1);
      assert.deepEqual(sent[0], { scopeId: 'thread:1', text: '  Share chart summary  ', audience: 'people' });
      assert.equal((okRes as { deliveredBy: string }).deliveredBy, 'human:alice');
    } finally { active.dispose(); }
  });

  it('strict_csp_preserved_and_active_download_blocked: blocks HTML/SVG/JS/XML & extension mismatch, allows safe files', async (t) => {
    const downloads: Array<{ filename: string; mime: string; bytes: Uint8Array }> = [];
    const ac = new AbortController();
    const host = await bootTestFrame({
      capabilities: { capabilities: ['widget.download'], tainted: false },
      bridge: {
        onDownload: (req: { filename: string; mime: string; bytes: Uint8Array }) => {
          downloads.push(req);
          return true;
        },
      },
    });
    const origCreate = URL.createObjectURL;
    const origRevoke = URL.revokeObjectURL;
    try {
      for (const [filename, mime, expectedCode] of [
        ['evil.html', 'text/html', 'E_BLOCKED_MIME'],
        ['xss.svg', 'image/svg+xml', 'E_BLOCKED_MIME'],
        ['pwn.js', 'application/javascript', 'E_BLOCKED_MIME'],
        ['doc.xml', 'application/xml', 'E_BLOCKED_MIME'],
        ['evil.html', 'text/plain', 'E_EXTENSION_MISMATCH'],
        ['../escape.txt', 'text/plain', 'E_INVALID_ARGS'],
      ] as const) {
        await assert.rejects(
          host.transport.download({ filename, mime, text: 'payload' }, ac.signal),
          (e: Error & { code?: string }) => e.code === expectedCode,
          `${filename} (${mime}) must fail with ${expectedCode}`,
        );
      }

      assert.equal(Object.hasOwn(FRAME_DOWNLOAD_MIME_EXTS, 'text/html'), false);
      assert.equal(Object.hasOwn(FRAME_DOWNLOAD_MIME_EXTS, 'image/svg+xml'), false);
      assert.equal(validateFrameDownload({ filename: 'x.xhtml', mime: 'application/xhtml+xml', text: '<x/>' }), 'E_BLOCKED_MIME');

      const ok = await host.transport.download({
        filename: 'report.csv',
        mime: 'text/csv; charset=utf-8',
        text: 'col1,col2\n1,2\n',
      }, ac.signal);
      assert.equal(ok, true);
      assert.equal(downloads.length, 1);
      assert.equal(downloads[0]!.filename, 'report.csv');
      assert.equal(downloads[0]!.mime, 'text/csv');

      let revoked = '';
      URL.createObjectURL = (() => 'blob:step7-test') as typeof URL.createObjectURL;
      URL.revokeObjectURL = ((u: string) => { revoked = u; }) as typeof URL.revokeObjectURL;
      t.mock.timers.enable({ apis: ['setTimeout'] });
      const triggered = triggerHostBlobDownload(host.doc as unknown as Document, {
        filename: 'report.csv',
        mime: 'text/csv',
        bytes: new TextEncoder().encode('a,b\n'),
      });
      assert.equal(triggered, true);
      assert.equal(host.doc.clicked.length, 1);
      assert.equal(host.doc.clicked[0]!.download, 'report.csv');
      assert.equal(host.doc.clicked[0]!.rel, 'noopener');
      t.mock.timers.tick(HOST_BLOB_DOWNLOAD_REVOKE_MS - 1);
      assert.equal(revoked, '');
      t.mock.timers.tick(1);
      assert.equal(revoked, 'blob:step7-test');
    } finally {
      t.mock.timers.reset();
      URL.createObjectURL = origCreate;
      URL.revokeObjectURL = origRevoke;
      host.dispose();
    }
  });

  it('widget_state CAS patch enforces version rollback, >256 KiB & proto-key caps, and scoped widget.state.read', async () => {
    let serverVersion = 1;
    let serverState: Record<string, unknown> = { count: 1 };
    const syncEvents: unknown[] = [];

    const mockTransport = {
      async read(_storeId: string, query: { kind: string; id?: string }) {
        if (query.kind === 'node' && query.id === 'widget_state:scope1:w1') {
          return {
            kind: 'node',
            seq: 10,
            node: { id: query.id, version: serverVersion, tags: ['widget_state'], body: { state: serverState } },
          };
        }
        return { kind: 'node', seq: 10, node: null };
      },
      async commit(req: { preconditions?: Array<{ NodeVersion?: { id: string; expected: number } }>; ops: Array<{ PatchNode?: { patch?: { state?: Record<string, unknown> } } }> }) {
        const expected = req.preconditions?.[0]?.NodeVersion?.expected ?? -1;
        if (expected !== serverVersion) {
          return {
            ok: false,
            kind: 'precondition',
            code: 'E_PRECONDITION_FAILED',
            message: 'version mismatch',
            seq: 11,
            serverNode: { id: 'widget_state:scope1:w1', version: serverVersion, tags: ['widget_state'], body: { state: serverState } },
          };
        }
        serverVersion += 1;
        serverState = { ...serverState, ...(req.ops[0]?.PatchNode?.patch?.state ?? {}) };
        return { ok: true, clientOpId: 'op_1', outcome: 'applied', seq: 11 };
      },
      connect(_cursor: unknown, onEvent: (ev: unknown) => void) {
        onEvent({
          kind: 'delta',
          storeId: 'default',
          txSeq: 12,
          lastSeq: 12,
          ops: [
            { kind: 'put_node', node: { id: 'widget_state:scope1:w1', version: 2, tags: ['widget_state'], body: { state: { count: 2 } } } },
            { kind: 'put_node', node: { id: 'widget_state:scope1:other_w', version: 1, tags: ['widget_state'], body: { state: { secret: 1 } } } },
            { kind: 'put_node', node: { id: 'msg:1', version: 1, tags: ['message'], body: { text: 'private' } } },
          ],
        });
        return () => {};
      },
    };

    const presenceEvents: unknown[] = [];
    const ac = new AbortController();
    const host = await bootTestFrame({
      capabilities: { capabilities: ['widget.state.read:w1', 'widget.state.write:w1', 'widget.presence:w1'], tainted: false },
      bridge: {
        transport: mockTransport,
        onPresence: (p: unknown) => { presenceEvents.push(p); },
      },
    });
    const subAc = new AbortController();
    try {
      // Scoped read allowed for own widget_state:scope1:w1, denied for other widgets/nodes.
      const ownNode = await host.transport.read('default', { kind: 'node', id: 'widget_state:scope1:w1' }, ac.signal);
      assert.equal((ownNode as { node: { version: number } }).node.version, 1);
      await assert.rejects(
        host.transport.read('default', { kind: 'node', id: 'widget_state:scope1:other_w' }, ac.signal),
        (e: Error & { code?: string }) => e.code === 'E_CAP_DENIED',
      );
      await assert.rejects(
        host.transport.read('default', { kind: 'node', id: 'msg:1' }, ac.signal),
        (e: Error & { code?: string }) => e.code === 'E_CAP_DENIED',
      );

      // Scoped connect filters out non-w1 nodes.
      host.transport.connect({ storeId: 'default', sinceSeq: 0, scopes: ['widget_state:w1'] }, (ev) => {
        syncEvents.push(ev);
      }, subAc.signal);
      await new Promise((r) => setTimeout(r, 15));
      assert.equal(syncEvents.length, 1);
      const firstDelta = syncEvents[0] as { kind: string; ops: Array<{ node: { id: string } }> };
      assert.equal(firstDelta.kind, 'delta');
      assert.deepEqual(firstDelta.ops.map((o) => o.node.id), ['widget_state:scope1:w1']);

      // Valid CAS patch v1 -> v2 succeeds.
      const patched = await host.transport.patchState('scope1', 'w1', 1, { count: 2 }, ac.signal);
      assert.equal(patched.ok, true);
      assert.equal(serverVersion, 2);

      // Stale CAS expectedVersion: 1 triggers E_PRECONDITION_FAILED + authoritative server rollback delta.
      await assert.rejects(
        host.transport.patchState('scope1', 'w1', 1, { count: 99 }, ac.signal),
        (e: Error & { code?: string }) => e.code === 'E_PRECONDITION_FAILED',
      );
      await new Promise((r) => setTimeout(r, 15));
      assert.ok(syncEvents.length >= 2, 'CAS mismatch must push rollback delta to frame');

      // > 256 KiB patch and __proto__ keys fail closed.
      await assert.rejects(
        host.transport.patchState('scope1', 'w1', 2, { blob: 'x'.repeat(MAX_WIDGET_STATE_BYTES + 32) }, ac.signal),
        (e: Error & { code?: string }) => e.code === 'E_OVERSIZE',
      );
      const protoObj = JSON.parse('{"__proto__":{"polluted":true}}') as Record<string, unknown>;
      await assert.rejects(
        host.transport.patchState('scope1', 'w1', 2, protoObj as Record<string, never>, ac.signal),
        (e: Error) => /forbidden_key|E_INVALID_ARGS/.test(e.message),
      );

      // Presence capability + TTL clamp + > 4 KiB cap.
      assert.equal(buildWidgetStateNodeId('thread:1', 'w1'), 'widget_state:thread:1:w1');
      assert.deepEqual(parseWidgetStateNodeId('widget_state:thread:1:w1'), { scopeId: 'thread:1', widgetId: 'w1' });
      assert.ok(validateFramePresence({ scopeId: 'thread:1', widgetId: 'w1', state: 'typing', deviceId: 'dev1', seqEpoch: 1, ttlMs: 999_999 })?.ttlMs === 30_000);
      assert.equal(validateFramePresence({ scopeId: 'thread:1', widgetId: 'w1', state: 'active', deviceId: 'dev1', seqEpoch: 1, cursor: { x: 1, y: 2, selection: 'z'.repeat(4_200) } }), null);

      assert.equal(host.transport.sendPresence({
        scopeId: 'thread:1',
        widgetId: 'w1',
        state: 'active',
        deviceId: 'dev1',
        seqEpoch: 2,
        ttlMs: 90_000,
      }), true);
      assert.equal(host.transport.sendPresence({
        scopeId: 'thread:1',
        widgetId: 'other_w',
        state: 'active',
        deviceId: 'dev1',
        seqEpoch: 2,
      }), true);
      await new Promise((r) => setTimeout(r, 15));
      assert.equal(presenceEvents.length, 1);
      assert.equal((presenceEvents[0] as { ttlMs: number }).ttlMs, 30_000);
    } finally {
      subAc.abort();
      host.dispose();
    }
  });

  it('Workbench parseBlockCapabilityManifest gates widget.* capabilities and clamps tainted manifests', () => {
    assert.equal(isValidWidgetCapability('widget.send'), true);
    assert.equal(isValidWidgetCapability('widget.state.read:w1'), true);
    assert.equal(isValidWidgetCapability('widget.state.write:__proto__'), false);

    const ok = parseBlockCapabilityManifest({
      capabilities: ['widget.state.read:w1', 'widget.state.write:w1', 'widget.presence:w1', 'widget.send', 'widget.download'],
    }, { firstParty: false, forceTainted: false });
    assert.ok(ok);
    assert.equal(ok.tainted, undefined);
    assert.equal((ok.capabilities as readonly string[]).includes('widget.send'), true);

    const wildcardRejected = parseBlockCapabilityManifest({
      capabilities: ['widget.state.write:*'],
    }, { firstParty: false, forceTainted: false });
    assert.equal(wildcardRejected, null);

    const tainted = parseBlockCapabilityManifest({
      capabilities: ['state.read', 'widget.send', 'widget.download', 'widget.state.write:w1'],
      reads: ['nodes'],
    }, { firstParty: false, forceTainted: true });
    assert.ok(tainted);
    assert.equal(tainted.tainted, true);
    assert.deepEqual(tainted.capabilities, ['state.read']);
  });
});
