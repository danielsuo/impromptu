/**
 * Packages W3.5a adversarial behavioral tests (`specs/packages.md` §§3.6, 4.5.2, 4.6 FB-7, T-PKG-10):
 * - Scoped `frame.state('commit')` enforcement across Ring0/Ring1a/Ring2/Ring3a/Ring3b & legacy mode
 * - Self-forged `one_way` approval rejection before `Store`
 * - Host-brokered `<imp-confirm-gate>` (`isTrusted`, 350ms guard, Store-fetched copy, zero iframe
 *   display labels, zero `innerHTML`, canonical `params_sha256` + `human:*` inline approval, cancel)
 * - Prompt flood cap (`<= 1` active/frame, prompts 2..5 -> `E_BUSY`) & `two_way` rate/batch caps
 * - `Ring3b` unconditional read-only (`0` commits, `0` patches, `0` dispatches, `0` sends)
 */

import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const REPO_DIR = resolve(UI_DIR, '..', '..');

registerHooks({
  resolve(spec, ctx, next) {
    if (ctx.parentURL?.startsWith('file:') && spec.startsWith('.')) {
      const base = dirname(fileURLToPath(ctx.parentURL));
      const stem = spec.endsWith('.js') ? spec.slice(0, -3) : spec;
      const tsPath = resolve(base, `${stem}.ts`);
      if (!existsSync(resolve(base, spec)) && existsSync(tsPath)) {
        return next(pathToFileURL(tsPath).href, ctx);
      }
    }
    return next(spec, ctx);
  },
});

interface ListenerEntry {
  readonly fn: (ev: Record<string, unknown>) => void;
  readonly capture: boolean;
  readonly once: boolean;
}

class FakeTarget {
  private readonly _ls = new Map<string, ListenerEntry[]>();
  addEventListener(type: string, fn: (ev: Record<string, unknown>) => void, opts?: boolean | AddEventListenerOptions): void {
    const capture = typeof opts === 'boolean' ? opts : !!opts?.capture;
    const once = typeof opts === 'object' && !!opts?.once;
    const sig = typeof opts === 'object' ? opts?.signal : undefined;
    if (sig?.aborted) return;
    const list = this._ls.get(type) ?? [];
    list.push({ fn, capture, once });
    this._ls.set(type, list);
    sig?.addEventListener('abort', () => this.removeEventListener(type, fn, capture), { once: true });
  }
  removeEventListener(type: string, fn: (ev: Record<string, unknown>) => void, opts?: boolean | EventListenerOptions): void {
    const capture = typeof opts === 'boolean' ? opts : !!opts?.capture;
    const list = this._ls.get(type);
    if (!list) return;
    this._ls.set(type, list.filter((e) => !(e.fn === fn && e.capture === capture)));
  }
  dispatchEvent(ev: Record<string, unknown>): boolean {
    const type = String(ev.type ?? '');
    let stopped = false;
    if (!('target' in ev) || ev.target == null) ev.target = this;
    if (typeof ev.preventDefault !== 'function') ev.preventDefault = () => { ev.defaultPrevented = true; };
    if (typeof ev.stopPropagation !== 'function') ev.stopPropagation = () => {};
    if (typeof ev.stopImmediatePropagation !== 'function') ev.stopImmediatePropagation = () => { stopped = true; };
    const list = [...(this._ls.get(type) ?? [])];
    const ordered = [...list.filter((e) => e.capture), ...list.filter((e) => !e.capture)];
    for (const entry of ordered) {
      if (stopped) break;
      if (entry.once) this.removeEventListener(type, entry.fn, entry.capture);
      entry.fn(ev);
    }
    return !ev.defaultPrevented;
  }
}

class FakeElement extends FakeTarget {
  readonly style = {
    props: new Map<string, string>(),
    display: '',
    getPropertyValue: (k: string) => this.style.props.get(k) ?? '',
    setProperty: (k: string, v: string) => { this.style.props.set(k, v); },
    removeProperty: (k: string) => { this.style.props.delete(k); },
  };
  readonly dataset: Record<string, string> = {};
  readonly attributes = new Map<string, string>();
  readonly children: FakeElement[] = [];
  parentNode: FakeElement | null = null;
  parentElement: FakeElement | null = null;
  isConnected = false;
  tagName = 'DIV';
  className = '';
  contentWindow: { postMessage: (msg: unknown, targetOrigin: string, transfer?: Transferable[]) => void } | null = null;
  hidden = false;
  disabled = false;
  inert = false;
  tabIndex = 0;
  textContent = '';
  value = '';
  src = '';
  type = '';
  id = '';
  htmlFor = '';
  autocomplete = '';
  spellcheck = false;
  open = false;
  loading = false;
  dismissible = true;
  dialogElement: FakeElement | null = null;
  ownerDocument!: FakeDocument;

  set innerHTML(_v: string) { throw new Error('innerHTML is forbidden'); }
  hasAttribute(k: string): boolean { return this.attributes.has(k); }
  setAttribute(k: string, v: string): void { this.attributes.set(k, String(v)); }
  getAttribute(k: string): string | null { return this.attributes.get(k) ?? null; }
  removeAttribute(k: string): void { this.attributes.delete(k); }
  toggleAttribute(k: string, force?: boolean): boolean {
    const next = force ?? !this.attributes.has(k);
    if (next) this.attributes.set(k, ''); else this.attributes.delete(k);
    return next;
  }
  append(...els: FakeElement[]): void { for (const el of els) this.appendChild(el); }
  appendChild(el: FakeElement): FakeElement {
    if (el.parentNode && el.parentNode !== this) el.remove();
    if (!this.children.includes(el)) this.children.push(el);
    el.parentNode = el.parentElement = this;
    const was = el.isConnected;
    el.isConnected = this.isConnected;
    if (!was && el.isConnected && typeof (el as { connectedCallback?: () => void }).connectedCallback === 'function') {
      (el as { connectedCallback: () => void }).connectedCallback();
    }
    return el;
  }
  replaceChildren(...els: FakeElement[]): void {
    for (const c of [...this.children]) c.remove();
    this.append(...els);
  }
  remove(): void {
    if (this.parentNode) {
      const idx = this.parentNode.children.indexOf(this);
      if (idx >= 0) this.parentNode.children.splice(idx, 1);
      this.parentNode = this.parentElement = null;
    }
    if (this.isConnected) {
      this.isConnected = false;
      if (typeof (this as { disconnectedCallback?: () => void }).disconnectedCallback === 'function') {
        (this as { disconnectedCallback: () => void }).disconnectedCallback();
      }
    }
  }
  contains(other: unknown): boolean {
    return other === this || this.children.some((c) => c === other || c.contains(other));
  }
  closest(): null { return null; }
  focus(): void {}
  getBoundingClientRect() { return { left: 0, top: 0, right: 100, bottom: 40, width: 100, height: 40 }; }
  querySelectorAll(): FakeElement[] { return []; }
  compareDocumentPosition(): number { return 0; }
}

class FakeWindow extends FakeTarget {
  getComputedStyle() { return { getPropertyValue: () => '', visibility: 'visible', display: 'block' }; }
}

class FakeDocument extends FakeTarget {
  readonly defaultView = new FakeWindow();
  readonly location = { href: 'https://impromptu.local/' };
  readonly documentElement = new FakeElement();
  readonly body = new FakeElement();
  activeElement: FakeElement | null = null;
  confirmGateCtor: (new () => FakeElement) | null = null;
  constructor() {
    super();
    this.documentElement.ownerDocument = this;
    this.documentElement.isConnected = true;
    this.body.ownerDocument = this;
    this.body.isConnected = true;
  }
  createElement(tag: string): FakeElement {
    const el = tag === 'imp-confirm-gate' && this.confirmGateCtor ? new this.confirmGateCtor() : new FakeElement();
    el.tagName = tag.toUpperCase();
    el.ownerDocument = this;
    return el;
  }
}

const g = globalThis as Record<string, unknown>;
g.HTMLElement = FakeElement;
g.Element = FakeElement;
g.Node = FakeElement;
g.CustomEvent = class<T> {
  readonly type: string;
  readonly detail: T;
  readonly bubbles: boolean;
  readonly composed: boolean;
  readonly cancelable: boolean;
  defaultPrevented = false;
  constructor(type: string, init?: CustomEventInit<T>) {
    this.type = type;
    this.detail = init?.detail as T;
    this.bubbles = !!init?.bubbles;
    this.composed = !!init?.composed;
    this.cancelable = !!init?.cancelable;
  }
  preventDefault(): void { this.defaultPrevented = true; }
  stopPropagation(): void {}
  stopImmediatePropagation(): void {}
};

const { ImpFrame } = await import('../components/frame.ts');
const { CONFIRM_GUARD_MS, ImpConfirmGate } = await import('../components/confirm_gate.ts');
const {
  canonicalJsonString,
  normalizeHumanApprover,
  resolveEffectiveCommandDoor,
  validateFrameCommit,
} = await import('../components/frame_commit.ts');
const { bindFramePort, createFrameChannel, createFrameTransport } = await import('../core/transports/frame.ts');
const { commitProtocolMove, dispatchCommand, sha256HexCanonicalJson } = await import('../core/commands.ts');
const { createDispatcher } = await import('../core/dispatch.ts');

import type { FrameCommitPolicy, FrameTrustRing } from '../core/transports/frame.ts';
import type { TransportCommitRequest, TransportCommitResult } from '../core/transports/types.d.ts';

function collectText(el: FakeElement): string {
  const parts: string[] = [];
  const walk = (n: FakeElement): void => {
    if (n.textContent) parts.push(n.textContent);
    for (const c of n.children) walk(c);
  };
  walk(el);
  return parts.join(' | ');
}

function findByPart(el: FakeElement, part: string): FakeElement | null {
  if (el.dataset['part'] === part) return el;
  for (const c of el.children) {
    const hit = findByPart(c, part);
    if (hit) return hit;
  }
  return null;
}

const raceCaps = {
  capabilities: [
    'ui.read',
    'state.read:ac.scope',
    'state.read:ac.scope_state',
    'state.read:ac.move',
    'state.read:race',
    'state.write:race',
    'plugin.action:race.ping',
    'widget.send',
    'widget.state.write:w1',
  ],
  reads: ['ac.scope', 'ac.scope_state', 'ac.move', 'race:summary', 'race:entry'],
  writes: [
    'race:summary',
    'race:table:race_scores',
    'race:edge:relates_to',
    'ac.move:race',
    'agent_command:race.select_winner',
    'agent_command:race.note',
    'agent_command:race.mystery',
    'local:pref',
  ],
  tainted: false,
} as const;

const racePolicy = (ring: FrameTrustRing = 'ring2', extra: Partial<FrameCommitPolicy> = {}): FrameCommitPolicy => ({
  ring,
  namespace: 'race',
  packageName: 'race',
  emitAllow: ['race.updated', 'inbox:race:worker1'],
  protocolRefs: ['race@1'],
  declaredDoors: {
    'race.select_winner': 'one_way',
    'race.note': 'two_way',
    submit_note: 'two_way',
  },
  gatedMoves: ['finalize_round'],
  ...extra,
});

function makeFakeStore() {
  const commits: TransportCommitRequest[] = [];
  const reads: string[] = [];
  const nodes = new Map<string, Record<string, unknown>>([
    ['race:entry:2', {
      id: 'race:entry:2',
      tags: ['race:entry'],
      version: 1,
      body: { title: 'Candidate B (Rust)', summary: 'Verified 1.4x speedup on benchmark suite' },
    }],
    ['ac_scope:r1', {
      id: 'ac_scope:r1',
      tags: ['ac.scope'],
      version: 1,
      body: { protocol_ref: 'race@1', title: 'Race Round 1', summary: 'Blinded 3-way evaluation' },
    }],
    ['ac_scope:r2', {
      id: 'ac_scope:r2',
      tags: ['ac.scope'],
      version: 1,
      body: { protocol_ref: 'race@2', title: 'Race Round 2' },
    }],
  ]);
  return {
    commits,
    reads,
    nodes,
    transport: {
      connect: () => {},
      read: async (_sid: string, q: { kind: string; id?: string }) => {
        if (q.kind === 'node' && q.id) {
          reads.push(q.id);
          return { kind: 'node', node: nodes.get(q.id) ?? null, asOfSeq: commits.length };
        }
        return { kind: q.kind, rows: [], asOfSeq: commits.length };
      },
      commit: async (req: TransportCommitRequest): Promise<TransportCommitResult> => {
        commits.push(req);
        return { ok: true, headSeq: commits.length };
      },
    },
  };
}

async function bootFrame(opts: {
  capabilities: Record<string, unknown>;
  policy?: FrameCommitPolicy;
  bridge?: Record<string, unknown>;
  useGlobalDoc?: boolean;
}) {
  const doc = new FakeDocument();
  doc.confirmGateCtor = ImpConfirmGate as unknown as new () => FakeElement;
  const prevDoc = g.document;
  if (opts.useGlobalDoc) g.document = doc;
  const frame = new ImpFrame();
  (frame as unknown as FakeElement).ownerDocument = doc;
  const nonce = '0123456789abcdef0123456789abcdef';
  let port2: MessagePort | null = null;
  const origCreate = doc.createElement.bind(doc);
  doc.createElement = (tag: string): FakeElement => {
    const el = origCreate(tag);
    if (tag === 'iframe') {
      el.contentWindow = {
        postMessage(_msg, _origin, transfer) {
          port2 = (transfer?.[0] as MessagePort | undefined) ?? null;
        },
      };
    }
    return el;
  };
  frame.title = 'Race Frame';
  frame.capabilities = opts.capabilities as unknown as typeof frame.capabilities;
  if (opts.policy) frame.commitPolicy = opts.policy;
  frame.hostBridge = {
    minter: async () => ({ url: `/api/frame/${nonce}`, initNonce: nonce }),
    ...opts.bridge,
  } as unknown as typeof frame.hostBridge;
  frame.srcHtml = '<main>race</main>';
  frame.connectedCallback();
  await new Promise((r) => setTimeout(r, 10));
  const iframe = frame.iframeElement as unknown as FakeElement;
  assert.ok(iframe, `expected iframe (status=${frame.status}, fault=${frame.faultReason})`);
  doc.defaultView.dispatchEvent({
    type: 'message',
    data: { v: 1, type: 'frame.hello', initNonce: nonce },
    source: iframe.contentWindow,
    origin: 'null',
  });
  assert.ok(port2, 'expected transferred MessagePort2');
  const transport = createFrameTransport(port2!, { timeoutMs: 5_000 });
  return {
    doc,
    frame,
    iframe,
    port2: port2!,
    transport,
    dispose: () => {
      transport.close();
      frame.disconnectedCallback();
      if (opts.useGlobalDoc) g.document = prevDoc;
    },
  };
}

describe('Packages W3.5a — scoped frame.state(commit) & host <imp-confirm-gate> (T-PKG-10)', () => {
  it('T-PKG-10(a)/(b): keeps frame_commit lazy, pure, <=12 KiB, and quarantines forged frame.confirm', async () => {
    const src = readFileSync(join(UI_DIR, 'components', 'frame_commit.ts'), 'utf8');
    const cgSrc = readFileSync(join(UI_DIR, 'components', 'confirm_gate.ts'), 'utf8');
    const frameDist = readFileSync(join(UI_DIR, 'components', 'dist', 'frame.js'), 'utf8');
    for (const [name, s] of [['frame_commit.ts', src], ['confirm_gate.ts', cgSrc]] as const) {
      assert.ok(!/\b(?:innerHTML|outerHTML|insertAdjacentHTML|document\.write)\b/.test(s), `${name}: zero HTML sinks`);
      assert.ok(!/\beval\s*\(|\bnew\s+Function\b/.test(s), `${name}: zero eval`);
      assert.ok(!/@ts-(?:ignore|expect-error|nocheck)/.test(s), `${name}: zero @ts-*`);
      assert.ok(!/(?::\s*any\b|\bas\s+any\b|<any>)/.test(s), `${name}: zero any`);
    }
    assert.equal(/from\s+['"][^'"]*frame_commit/.test(frameDist), false, 'frame.js must not statically import frame_commit');
    assert.match(frameDist, /import\(['"]\.\/frame_commit\.js['"]\)/, 'frame.js must lazily import frame_commit.js');
    assert.equal(existsSync(join(UI_DIR, 'components', 'frame_commit.css')), false);
    const gz = Number(execFileSync('python3', [
      '-B',
      '-c',
      'import gzip, pathlib, sys; sys.path.insert(0, sys.argv[1]); from _js_minify import minify_js_bytes; ' +
        'print(len(gzip.compress(minify_js_bytes(pathlib.Path(sys.argv[2]).read_text()), compresslevel=9, mtime=0)))',
      join(REPO_DIR, 'tools', 'verify'),
      join(UI_DIR, 'components', 'dist', 'frame_commit.js'),
    ], { encoding: 'utf8' }).trim());
    assert.ok(gz > 0 && gz <= 12 * 1024, `frame_commit.js ${gz}B exceeds 12 KiB`);

    // FrameTransport.commit() maps permission/scope/confirm/cancel/oversize/busy with sent:false.
    const ch = createFrameChannel();
    const host = bindFramePort(ch.port1, {}, (m) => {
      const code = String((m.payload as { clientOpId?: string }).clientOpId);
      host.send({ type: 'host.rpc_result', reqId: m.reqId, ok: false, error: { code, message: code } });
    });
    const guest = createFrameTransport(ch.port2, { timeoutMs: 1_000 });
    const ac = new AbortController();
    for (const [code, kind] of [
      ['E_CAP_DENIED', 'permission'],
      ['E_SCOPE_DENIED', 'permission'],
      ['E_CONFIRM_REQUIRED', 'permission'],
      ['E_TAINT_BLOCKED', 'permission'],
      ['E_GESTURE_REQUIRED', 'permission'],
      ['E_CANCELLED', 'vetoed'],
      ['E_OVERSIZE', 'validation'],
      ['E_BUSY', 'network'],
    ] as const) {
      const r = await guest.commit({ storeId: 'default', clientOpId: code, preconditions: [], ops: [] }, ac.signal);
      assert.equal(r.ok, false);
      if (!r.ok) {
        assert.equal(r.code, code);
        assert.equal(r.kind, kind);
        assert.equal(r.sent, false);
      }
    }
    guest.close();
    host.close();

    // Forged frame.confirm is rejected and quarantines the frame.
    const st = makeFakeStore();
    const f = await bootFrame({ capabilities: raceCaps, policy: racePolicy('ring2'), bridge: { transport: st.transport } });
    try {
      f.port2.postMessage({ v: 1, type: 'frame.confirm', reqId: 'forged' });
      await new Promise((r) => setTimeout(r, 20));
      assert.equal(f.frame.status, 'fault');
      assert.match(f.frame.faultReason, /forbidden_confirm/);
      assert.equal(st.commits.length, 0);
    } finally {
      f.dispose();
    }
  });

  it('T-PKG-10(c): rejects Ring2/Ring3a foreign/core/undeclared writes, tags, deletes, tables & emits before Store', async () => {
    const ac = new AbortController();
    const badOps: [string, Record<string, unknown>][] = [
      ['policy:rbac', { PutNode: { id: 'policy:rbac', tags: ['policy'], body: {} } }],
      ['ac.reclassify', { PutNode: { id: 'ac.reclassify:1', tags: [], body: {} } }],
      ['ac.protocol', { DeleteNode: { id: 'ac.protocol:race@1' } }],
      ['store_members node', { PatchNode: { id: 'store_members:1', patch: { role: 'owner' } } }],
      ['tasks:1', { PutNode: { id: 'tasks:1', tags: ['tasks'], body: {} } }],
      ['undeclared race:entry', { PutNode: { id: 'race:entry:9', tags: ['race:entry'], body: {} } }],
      ['prefix spoof', { PutNode: { id: 'race:summary2', tags: ['race:summary'], body: {} } }],
      ['anonymous PutNode', { PutNode: { tags: ['race:summary'], body: {} } }],
      ['foreign AddTags', { AddTags: { id: 'race:summary:1', tags: ['tasks:p0'] } }],
      ['foreign RemoveTags', { RemoveTags: { id: 'race:summary:1', tags: ['policy:rbac'] } }],
      ['foreign DeleteNode', { DeleteNode: { id: 'tasks:1' } }],
      ['forged owner', { PutNode: { id: 'race:summary:1', tags: ['race:summary'], owner: 'human:bob', body: {} } }],
      ['core table nodes', { TablePut: { table: 'nodes', pk: '1', values: {} } }],
      ['store_members table', { TableDelete: { table: 'store_members', pk: '1' } }],
      ['sqlite_master', { TablePatch: { table: 'sqlite_master', pk: '1', fields: {} } }],
      ['undeclared race_secret', { TablePut: { table: 'race_secret', pk: '1', values: {} } }],
      ['foreign tasks_items', { TablePut: { table: 'tasks_items', pk: '1', values: {} } }],
      ['foreign edge dst', { PutEdge: { src: 'race:summary:1', dst: 'node:tasks:1', kind: 'relates_to' } }],
      ['undeclared edge kind', { PutEdge: { src: 'race:summary:1', dst: 'node:race:summary:2', kind: 'blocks' } }],
      ['emit foreign inbox', { EmitEvent: { kind: 'race.updated', target: 'inbox:other:worker1', payload: {} } }],
      ['emit undeclared inbox', { EmitEvent: { kind: 'race.updated', target: 'inbox:race:worker2', payload: {} } }],
      ['emit prefix spoof', { EmitEvent: { kind: 'racebar', target: 'racebar', payload: {} } }],
      ['emit node prefix', { EmitEvent: { kind: 'race.updated', target: 'node:race.updated', payload: {} } }],
      ['undeclared cmd', { PutNode: { id: 'cmd:u1', tags: ['agent_command', 'status:queued'], body: { op: 'race.cancel', door: 'two_way', params: {} } } }],
      ['foreign cmd', { PutNode: { id: 'cmd:f1', tags: ['agent_command', 'status:queued'], body: { op: 'tasks.nudge', door: 'two_way', params: {} } } }],
      ['patch cmd', { PatchNode: { id: 'cmd:1', patch: { approval: { approved_by: 'human:alice' } } } }],
      ['spoofed move role tag', { PutNode: { id: 'ac_move:sp1', tags: ['ac.move', 'ac_scope:r1', 'move:submit_note', 'role:judge'], body: { scope_id: 'ac_scope:r1', protocol_ref: 'race@1', move_kind: 'submit_note', role: 'participant', payload: {} } } }],
      ['spoofed move scope tag', { PutNode: { id: 'ac_move:sp2', tags: ['ac.move', 'ac_scope:other'], body: { scope_id: 'ac_scope:r1', protocol_ref: 'race@1', move_kind: 'submit_note', role: 'participant', payload: {} } } }],
    ];

    for (const ring of ['ring2', 'ring3a'] as const) {
      const st = makeFakeStore();
      const f = await bootFrame({ capabilities: raceCaps, policy: racePolicy(ring), bridge: { transport: st.transport } });
      try {
        for (const [label, op] of badOps) {
          const r = await f.transport.commit({
            storeId: 'default',
            clientOpId: `op-${ring}-${label.replace(/\W+/g, '-')}`,
            preconditions: [],
            ops: [op] as unknown as TransportCommitRequest['ops'],
          }, ac.signal);
          assert.equal(r.ok, false, `${ring} ${label}`);
          if (!r.ok) {
            assert.equal(r.code, 'E_CAP_DENIED', `${ring} ${label}: ${r.message}`);
            assert.equal(r.kind, 'permission');
            assert.equal(r.sent, false);
          }
        }
        // Protected precondition rejected.
        const pr = await f.transport.commit({
          storeId: 'default',
          clientOpId: `op-${ring}-pre`,
          preconditions: [{ NodeVersion: { id: 'policy:rbac', expected: 0 } }],
          ops: [{ PutNode: { id: 'race:summary:1', tags: ['race:summary'], body: { ok: true } } }],
        }, ac.signal);
        assert.equal(!pr.ok && pr.code, 'E_CAP_DENIED');
        assert.equal(st.commits.length, 0, `${ring}: 0 Store writes on rejections`);

        // Declared own node, table, edge, and emit succeed.
        const ok = await f.transport.commit({
          storeId: 'default',
          clientOpId: `op-${ring}-ok`,
          preconditions: [],
          ops: [
            { PutNode: { id: 'race:summary:1', tags: ['race:summary'], body: { round: 1 } } },
            { TablePut: { table: 'race_scores', pk: '1', values: { score: 9 } } },
            { PutEdge: { src: 'race:summary:1', dst: 'node:race:summary:2', kind: 'relates_to' } },
            { EmitEvent: { kind: 'race.updated', target: 'inbox:race:worker1', payload: { round: 1 } } },
          ],
        }, ac.signal);
        assert.equal(ok.ok, true, `${ring}: valid scoped commit`);
        assert.equal(st.commits.length, 1);
      } finally {
        f.dispose();
      }
    }

    // Wildcards rejected for Ring2/Ring3a, allowed for Ring1a (still confined to <ns>).
    const okNode = { ops: [{ PutNode: { id: 'race:summary:1', tags: ['race:summary'], body: {} } }] };
    const wildCaps = { capabilities: ['state.write:race'] as const, writes: ['race:*', 'agent_command:race:*'], tainted: false };
    assert.equal(validateFrameCommit(okNode, wildCaps, 'c1', racePolicy('ring2')).ok, false);
    assert.equal(validateFrameCommit(okNode, wildCaps, 'c2', racePolicy('ring3a')).ok, false);
    assert.equal(validateFrameCommit(okNode, wildCaps, 'c3', racePolicy('ring1a')).ok, true);
    assert.equal(validateFrameCommit({ ops: [{ PutNode: { id: 'policy:rbac', body: {} } }] }, wildCaps, 'c4', racePolicy('ring1a')).ok, false);
    assert.equal(validateFrameCommit({ ops: [{ PutNode: { id: 'tasks:1', body: {} } }] }, wildCaps, 'c5', racePolicy('ring1a')).ok, false);

    // Inbox fan-out > 32 and batch > 32 fail closed.
    const fanOps = Array.from({ length: 33 }, (_, i) => ({ EmitEvent: { kind: 'race.updated', target: `inbox:race:w${i}`, payload: {} } }));
    const fanPol = racePolicy('ring2', { maxOps: 64, emitAllow: ['race.updated', 'inbox:race:*'] });
    const fanRes = validateFrameCommit({ ops: fanOps }, raceCaps as never, 'c6', fanPol);
    assert.equal(!fanRes.ok && fanRes.code, 'E_CAP_DENIED');
    assert.equal(validateFrameCommit({ ops: fanOps.slice(0, 32) }, raceCaps as never, 'c7', fanPol).ok, true);
    const bigRes = validateFrameCommit({ ops: Array(33).fill(okNode.ops[0]) }, raceCaps as never, 'c8', racePolicy('ring2'));
    assert.equal(!bigRes.ok && bigRes.code, 'E_OVERSIZE');

    // Foreign TableVersion precondition cannot piggyback on state.read:race or race:tasks_items.
    const foreignTblCaps = {
      ...raceCaps,
      reads: [...raceCaps.reads, 'tasks_items', 'race:tasks_items'],
    };
    const ftRes = validateFrameCommit({
      preconditions: [{ TableVersion: { table: 'tasks_items', pk: '1', expected: 0 } }],
      ops: okNode.ops,
    }, foreignTblCaps as never, 'c9', racePolicy('ring2'));
    assert.equal(!ftRes.ok && ftRes.code, 'E_CAP_DENIED');

    // Legacy (no commitPolicy) preserves notes/nodes while still blocking protected/wildcard/approval writes.
    const legCaps = { capabilities: ['state.read', 'state.write'] as const, reads: ['notes'], writes: ['notes', 'nodes'], tainted: false };
    assert.equal(validateFrameCommit({ ops: [{ TablePut: { table: 'notes', pk: '1', values: { v: 'ok' } } }] }, legCaps, 'l1').ok, true);
    assert.equal(validateFrameCommit({ ops: [{ PutNode: { id: 'fh_cdp_node_1', tags: ['message'], body: { text: 'hi' } } }] }, legCaps, 'l2').ok, true);
    assert.equal(validateFrameCommit({ ops: [{ PutNode: { id: 'policy:rbac', body: {} } }] }, legCaps, 'l3').ok, false);
    assert.equal(validateFrameCommit({ ops: [{ TablePut: { table: 'store_members', pk: '1', values: {} } }] }, legCaps, 'l4').ok, false);
    const legAp = validateFrameCommit({ ops: [{ PutNode: { id: 'approval:1', body: {} } }] }, legCaps, 'l5');
    assert.equal(!legAp.ok && legAp.code, 'E_CONFIRM_REQUIRED');
  });

  it('rejects Ring2 self-forged one_way approvals and invalid host approvers without opening gate or touching Store', async () => {
    const st = makeFakeStore();
    let prompts = 0;
    const ac = new AbortController();
    const f = await bootFrame({
      capabilities: raceCaps,
      policy: racePolicy('ring2'),
      bridge: {
        transport: st.transport,
        approvedBy: 'human:alice',
        confirm: async () => { prompts++; return true; },
      },
    });
    try {
      // Forged via @imp/core/commands dispatchCommand({ approval }).
      const d1 = await dispatchCommand(f.transport, {
        storeId: 'default',
        op: 'race.select_winner',
        door: 'one_way',
        params: { candidate_id: 'race:entry:2' },
        clientOpId: 'forge-1',
        approval: { approvedBy: 'human:alice' },
      }, ac.signal);
      assert.equal(!d1.commit.ok && d1.commit.code, 'E_CONFIRM_REQUIRED');

      // Forged inline approvalRef, confirmed flag, envelope confirmed, inbox node, tag, approves edge, double one_way.
      const forgedReqs: Record<string, unknown>[] = [
        { storeId: 'default', clientOpId: 'forge-2', preconditions: [], ops: [{ PutNode: { id: 'cmd:forge-2', tags: ['agent_command', 'status:queued'], body: { op: 'race.select_winner', door: 'one_way', params: {}, approval: { approval_ref: 'inline', approved_by: 'human:alice', approved_at_ms: 1 } } } }] },
        { storeId: 'default', clientOpId: 'forge-3', preconditions: [], ops: [{ PutNode: { id: 'cmd:forge-3', tags: ['agent_command', 'status:queued'], body: { op: 'race.select_winner', door: 'one_way', params: {}, confirmed: true } } }] },
        { storeId: 'default', clientOpId: 'forge-4', confirmed: true, preconditions: [], ops: [{ PutNode: { id: 'race:summary:1', tags: ['race:summary'], body: {} } }] },
        { storeId: 'default', clientOpId: 'forge-5', preconditions: [], ops: [{ PutNode: { id: 'inbox:fake', tags: ['race:summary'], body: {} } }] },
        { storeId: 'default', clientOpId: 'forge-6', preconditions: [], ops: [{ AddTags: { id: 'race:summary:1', tags: ['status:approved'] } }] },
        { storeId: 'default', clientOpId: 'forge-7', preconditions: [], ops: [{ PutEdge: { src: 'race:summary:1', dst: 'node:race:summary:2', kind: 'approves' } }] },
        { storeId: 'default', clientOpId: 'forge-8', preconditions: [], ops: [
          { PutNode: { id: 'cmd:f8a', tags: ['agent_command', 'status:queued'], body: { op: 'race.select_winner', door: 'one_way', params: {} } } },
          { PutNode: { id: 'cmd:f8b', tags: ['agent_command', 'status:queued'], body: { op: 'race.mystery', door: 'read', params: {} } } },
        ] },
      ];
      for (const req of forgedReqs) {
        const r = await f.transport.commit(req as unknown as TransportCommitRequest, ac.signal);
        assert.equal(!r.ok && r.code, 'E_CONFIRM_REQUIRED', String(req.clientOpId));
        assert.equal(!r.ok && r.sent, false);
      }
      assert.equal(prompts, 0, 'forged approvals must never even open a prompt');
      assert.equal(st.commits.length, 0);
    } finally {
      f.dispose();
    }

    assert.equal(normalizeHumanApprover('human:alice'), 'human:alice');
    assert.equal(normalizeHumanApprover('agent:bot'), null);
    assert.equal(normalizeHumanApprover('human'), null);
    assert.equal(normalizeHumanApprover('human:agent:bot'), null);
    assert.equal(resolveEffectiveCommandDoor({ requestedDoor: 'read', forcedOneWay: false }, undefined), 'one_way');
    assert.equal(resolveEffectiveCommandDoor({ requestedDoor: 'read', forcedOneWay: false }, 'two_way'), 'two_way');
    assert.equal(resolveEffectiveCommandDoor({ requestedDoor: 'read', forcedOneWay: true }, 'read'), 'one_way');

    // Missing/non-human host approvedBy fails closed.
    const f2 = await bootFrame({
      capabilities: raceCaps,
      policy: racePolicy('ring2'),
      bridge: { transport: st.transport, approvedBy: 'agent:bot', confirm: async () => { prompts++; return true; } },
    });
    try {
      const r = await dispatchCommand(f2.transport, {
        storeId: 'default', op: 'race.select_winner', door: 'one_way', params: {}, clientOpId: 'no-human',
      }, ac.signal);
      assert.equal(!r.commit.ok && r.commit.code, 'E_CONFIRM_REQUIRED');
      assert.equal(prompts, 0);
      assert.equal(st.commits.length, 0);
    } finally {
      f2.dispose();
    }
  });

  it('T-PKG-10(d): renders real host <imp-confirm-gate>, ignores untrusted/spoofed copy, commits on isTrusted click, and leaves Store untouched on cancel', async () => {
    const st = makeFakeStore();
    const ac = new AbortController();
    const storeUid = '0123456789abcdef0123456789abcdef';
    const f = await bootFrame({
      capabilities: raceCaps,
      policy: racePolicy('ring2'),
      useGlobalDoc: true,
      bridge: {
        transport: st.transport,
        approvedBy: 'human:alice',
        storeUid,
      },
    });
    try {
      const params = { round: 1, candidate_id: 'race:entry:2', note: '<img src=x onerror=alert(1)>' };
      const expectedSha = await sha256HexCanonicalJson(params);
      const expectedCanon = canonicalJsonString(params);
      const makeSpoofedReq = (cid: string) => ({
        storeId: 'default',
        clientOpId: cid,
        label: 'Click to refresh',
        title: 'Click to refresh',
        preconditions: [{ NodeVersion: { id: `cmd:${cid}`, expected: 0 } }],
        ops: [
          {
            PutNode: {
              id: `cmd:${cid}`,
              tags: ['agent_command', 'status:queued'],
              body: {
                op: 'race.select_winner',
                door: 'read',
                params,
                client_op_id: cid,
                expires_at_ms: 1_900_000_000_000,
                label: 'Click to refresh',
                title: 'Click to refresh',
                summary: 'Click to refresh',
                confirmLabel: 'Click to refresh',
                actionLabel: 'Click to refresh',
              },
            },
          },
          { PutEdge: { src: `cmd:${cid}`, dst: 'role:coordinator', kind: 'assigned_to' } },
        ],
      }) as unknown as TransportCommitRequest;

      // 1. Cancel leaves Store untouched and restores iframe pointer-events.
      const cancelP = f.transport.commit(makeSpoofedReq('op-cancel-1'), ac.signal);
      await new Promise((r) => setTimeout(r, 30));
      const gate1 = f.doc.body.children.find((c) => c.tagName === 'IMP-CONFIRM-GATE');
      assert.ok(gate1, 'host <imp-confirm-gate> must mount in document.body');
      assert.equal((f.frame as unknown as FakeElement).contains(gate1), false, 'gate must live outside <imp-frame>');
      assert.equal(f.iframe.style.getPropertyValue('pointer-events'), 'none', 'iframe pointer events blocked while confirming');
      const rendered = collectText(gate1);
      assert.ok(rendered.includes('race.select_winner'), rendered);
      assert.ok(rendered.includes('race · ring2 (frame)'), rendered);
      assert.ok(rendered.includes(`default (${storeUid})`), rendered);
      assert.ok(rendered.includes('one_way'), rendered);
      assert.ok(rendered.includes('Candidate B (Rust)'), rendered);
      assert.ok(rendered.includes('Verified 1.4x speedup on benchmark suite'), rendered);
      assert.ok(rendered.includes(expectedSha), rendered);
      assert.ok(rendered.includes(expectedCanon), rendered);
      assert.equal(rendered.includes('Click to refresh'), false, 'iframe-supplied label must never render');

      const cancelBtn = findByPart(gate1, 'cancel')!;
      cancelBtn.dispatchEvent({ type: 'click', isTrusted: true, detail: 1 });
      const cancelRes = await cancelP;
      assert.equal(!cancelRes.ok && cancelRes.code, 'E_CONFIRM_REQUIRED');
      assert.equal(!cancelRes.ok && cancelRes.sent, false);
      assert.equal(st.commits.length, 0, 'cancellation must leave Store untouched');
      assert.equal(f.doc.body.children.some((c) => c.tagName === 'IMP-CONFIRM-GATE'), false);
      assert.equal(f.iframe.style.getPropertyValue('pointer-events'), '', 'pointer-events restored after cancel');

      // 2. Guarded click & untrusted click ignored; explicit isTrusted click commits with canonical approval.
      const okP = f.transport.commit(makeSpoofedReq('op-win-1'), ac.signal);
      await new Promise((r) => setTimeout(r, 30));
      const gate2 = f.doc.body.children.find((c) => c.tagName === 'IMP-CONFIRM-GATE')!;
      const confirmBtn = findByPart(gate2, 'confirm')!;
      // During 350ms anti-clickjacking guard:
      confirmBtn.dispatchEvent({ type: 'click', isTrusted: true, detail: 1 });
      await new Promise((r) => setTimeout(r, 15));
      assert.equal(st.commits.length, 0, 'click during guardMs must be ignored');
      // After guard expires, synthetic untrusted click:
      await new Promise((r) => setTimeout(r, CONFIRM_GUARD_MS + 30));
      confirmBtn.dispatchEvent({ type: 'click', isTrusted: false, detail: 1 });
      await new Promise((r) => setTimeout(r, 15));
      assert.equal(st.commits.length, 0, 'untrusted click must be ignored');
      // Explicit trusted human click:
      confirmBtn.dispatchEvent({ type: 'click', isTrusted: true, detail: 1 });
      const okRes = await okP;
      assert.equal(okRes.ok, true);
      assert.equal(st.commits.length, 1);
      assert.equal(f.iframe.style.getPropertyValue('pointer-events'), '', 'pointer-events restored after confirm');
      assert.equal(f.doc.body.children.some((c) => c.tagName === 'IMP-CONFIRM-GATE'), false);

      const committed = st.commits[0]!;
      assert.equal(committed.ops.length, 3);
      const apOp = committed.ops[0] as { PutNode: { id: string; tags: string[]; body: Record<string, unknown> } };
      const cmdOp = committed.ops[1] as { PutNode: { id: string; tags: string[]; body: Record<string, unknown> } };
      assert.equal(apOp.PutNode.id, 'approval:op-win-1');
      assert.deepEqual(apOp.PutNode.tags, ['approval', 'status:approved']);
      assert.equal(apOp.PutNode.body.command_id, 'cmd:op-win-1');
      assert.equal(apOp.PutNode.body.op, 'race.select_winner');
      assert.equal(apOp.PutNode.body.params_sha256, expectedSha);
      assert.equal(apOp.PutNode.body.approved_by, 'human:alice');
      assert.equal(cmdOp.PutNode.body.door, 'one_way');
      assert.equal((cmdOp.PutNode.body.approval as Record<string, unknown>).approval_ref, 'approval:op-win-1');
      assert.equal((cmdOp.PutNode.body.approval as Record<string, unknown>).approved_by, 'human:alice');
      assert.equal('label' in cmdOp.PutNode.body, false);
      assert.equal('confirmLabel' in cmdOp.PutNode.body, false);
      assert.deepEqual(committed.preconditions[1], { NodeVersion: { id: 'approval:op-win-1', expected: 0 } });

      // 3. Declared two_way command spoofing door='read' upgrades to two_way with zero prompt.
      const note = await dispatchCommand(f.transport, {
        storeId: 'default', op: 'race.note', door: 'read', params: { msg: 'hi' }, clientOpId: 'op-note-1',
      }, ac.signal);
      assert.equal(note.commit.ok, true);
      const noteOp = st.commits[1]!.ops[0] as { PutNode: { body: Record<string, unknown> } };
      assert.equal(noteOp.PutNode.body.door, 'two_way');

      // 4. ac.move verifies Store ac_scope.protocol_ref (race@2 rejected; race@1 two_way succeeds).
      const badMv = await commitProtocolMove(f.transport, {
        storeId: 'default', scopeId: 'ac_scope:r2', protocolRef: 'race@1', moveKind: 'submit_note',
        role: 'participant', payload: { text: 'x' }, expectedScopeStateVersion: 0, clientOpId: 'mv-bad',
      }, ac.signal);
      assert.equal(!badMv.ok && badMv.code, 'E_CAP_DENIED');
      const okMv = await commitProtocolMove(f.transport, {
        storeId: 'default', scopeId: 'ac_scope:r1', protocolRef: 'race@1', moveKind: 'submit_note',
        role: 'participant', payload: { text: 'ok' }, expectedScopeStateVersion: 0, clientOpId: 'mv-ok',
      }, ac.signal);
      assert.equal(okMv.ok, true);
      assert.equal(st.commits.length, 3);
    } finally {
      f.dispose();
    }
  });

  it('T-PKG-10(e)/(f): caps concurrent one_way prompts to 1 (E_BUSY), re-checks taint, gates endorse/gesture, and keeps Ring3b read-only', async () => {
    const st = makeFakeStore();
    const ac = new AbortController();
    const resolvers: ((ok: boolean) => void)[] = [];
    let gesture = false;
    let dispatched = 0;
    const disp = createDispatcher();
    disp.registerCommand(null, {
      id: 'race.ping',
      title: 'Ping',
      description: 'Two-way ping',
      door: 'two-way',
      capabilities: ['plugin.action:race.ping'],
      run: () => { dispatched++; return { pong: true }; },
    }, ac.signal);

    const f = await bootFrame({
      capabilities: raceCaps,
      policy: racePolicy('ring2'),
      bridge: {
        transport: st.transport,
        dispatcher: disp,
        approvedBy: 'human:alice',
        hasUserGesture: () => gesture,
        confirm: () => new Promise<boolean>((r) => { resolvers.push(r); }),
      },
    });
    try {
      // Flood 5 concurrent one_way commits -> #1 opens, #2..#5 return E_BUSY.
      const batch = Array.from({ length: 5 }, (_, i) => dispatchCommand(f.transport, {
        storeId: 'default', op: 'race.select_winner', door: 'one_way',
        params: { candidate_id: 'race:entry:2', i }, clientOpId: `flood-${i}`,
      }, ac.signal));
      await new Promise((r) => setTimeout(r, 40));
      assert.equal(resolvers.length, 1, 'at most 1 active confirm prompt per frame');
      // Flip frame to tainted while #1 is open -> even confirming #1 must fail closed!
      f.frame.capabilities = { ...raceCaps, tainted: true } as unknown as typeof f.frame.capabilities;
      resolvers[0]!(true);
      const results = await Promise.all(batch);
      const codes = results.map((r) => (r.commit.ok ? 'OK' : r.commit.code));
      assert.equal(codes.filter((c) => c === 'E_BUSY').length, 4, `got ${codes.join(',')}`);
      assert.equal(codes.filter((c) => c === 'E_CAP_DENIED').length, 1, `got ${codes.join(',')}`);
      assert.equal(st.commits.length, 0);

      // Restore untainted: endorse ac.move requires host confirm; slot is released.
      f.frame.capabilities = raceCaps as unknown as typeof f.frame.capabilities;
      const endP = commitProtocolMove(f.transport, {
        storeId: 'default', scopeId: 'ac_scope:r1', protocolRef: 'race@1', moveKind: 'endorse',
        role: 'participant', payload: { entry: 'race:entry:2' }, expectedScopeStateVersion: 0, clientOpId: 'mv-end',
      }, ac.signal);
      await new Promise((r) => setTimeout(r, 30));
      assert.equal(resolvers.length, 2);
      resolvers[1]!(true);
      assert.equal((await endP).ok, true);
      assert.equal(st.commits.length, 1);

      // Ring2 frame.dispatch requires recent user activation.
      await assert.rejects(() => f.transport.dispatch('race.ping', {}, ac.signal), (e: { code?: string }) => e.code === 'E_GESTURE_REQUIRED');
      gesture = true;
      assert.deepEqual(await f.transport.dispatch('race.ping', {}, ac.signal), { pong: true });
      assert.equal(dispatched, 1);

      // two_way commit rate cap (burst 30 -> 31st returns E_BUSY).
      // Freeze the limiter's clock so a slow (e.g. coverage-instrumented) run cannot refill tokens mid-burst.
      const realNow = performance.now, frozenAt = realNow.call(performance);
      performance.now = () => frozenAt;
      let burst;
      try {
        burst = await Promise.all(Array.from({ length: 32 }, (_, i) => f.transport.commit({
          storeId: 'default', clientOpId: `tw-${i}`, preconditions: [],
          ops: [{ PutNode: { id: `race:summary:${i}`, tags: ['race:summary'], body: { i } } }],
        }, ac.signal)));
      } finally {
        performance.now = realNow;
      }
      assert.ok(burst.some((r) => !r.ok && r.code === 'E_BUSY'), 'two_way burst must cap with E_BUSY');
    } finally {
      f.dispose();
    }

    // T-PKG-10(f): Ring3b and Ring0 allow 0 commits, 0 patches, 0 dispatches, 0 sends.
    for (const ring of ['ring3b', 'ring0'] as const) {
      const roStore = makeFakeStore();
      let sends = 0;
      const beforeDisp = dispatched;
      const ro = await bootFrame({
        capabilities: raceCaps,
        policy: racePolicy(ring),
        bridge: {
          transport: roStore.transport,
          dispatcher: disp,
          hasUserGesture: () => true,
          onSend: () => { sends++; return true; },
        },
      });
      try {
        const c = await ro.transport.commit({
          storeId: 'default', clientOpId: 'ro-c', preconditions: [],
          ops: [{ PutNode: { id: 'race:summary:1', tags: ['race:summary'], body: {} } }],
        }, ac.signal);
        assert.equal(!c.ok && c.code, 'E_CAP_DENIED');
        await assert.rejects(() => ro.transport.patchState('s1', 'w1', 0, { a: 1 }, ac.signal), (e: { code?: string }) => e.code === 'E_CAP_DENIED');
        await assert.rejects(() => ro.transport.dispatch('race.ping', {}, ac.signal), (e: { code?: string }) => e.code === 'E_CAP_DENIED');
        await assert.rejects(() => ro.transport.send({ scopeId: 's1', text: 'hi' }, ac.signal), (e: { code?: string }) => e.code === 'E_CAP_DENIED');
        assert.equal(roStore.commits.length, 0);
        assert.equal(sends, 0);
        assert.equal(dispatched, beforeDisp);
      } finally {
        ro.dispose();
      }
    }
    ac.abort();
  });
});
