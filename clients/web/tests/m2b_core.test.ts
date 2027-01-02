/**
 * Deterministic unit, adversarial security-boundary, and static-purity suite for all 6 M2b
 * headless v2.0 modules: `ui/core/webmcp/{registry,browser}.ts`, `clients/web/shell/webmcp_server.ts`, and
 * `ui/core/{mount,layout,widgets}.ts` (paired with live headless Chrome CDP tests in
 * `clients/web/tests/m2b_core_cdp.test.ts`).
 */

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { gzipSync } from 'node:zlib';

registerHooks({
  resolve(spec, ctx, next) {
    if (ctx.parentURL?.includes('/clients/web/core/webmcp/dist/') && spec.startsWith('../') && spec.endsWith('.js')) {
      return next(`../../dist/${spec.slice(3)}`, ctx);
    }
    if (ctx.parentURL?.includes('/clients/web/shell/dist/') && spec.startsWith('../core/') && spec.endsWith('.js')) {
      return next(`../../core/dist/${spec.slice('../core/'.length)}`, ctx);
    }
    return next(spec, ctx);
  },
});

import { createDispatcher } from '../core/dist/dispatch.js';
import { signal } from '../core/dist/reactive.js';
import { FIRST_PARTY_MANIFEST, clampTaintedManifest, createConfirmSeal } from '../core/dist/doors.js';
import { createDrivableRegistry } from '../core/dist/drivable.js';
import { dismissTopOverlay, getTopOverlay, pushFocusScope, resetFocusState } from '../core/dist/focus.js';
import { createKeyEngine } from '../core/dist/key.js';
import {
  MAX_CLOSED_PANES,
  MAX_FREE_FLOATS,
  MAX_LAYOUT_DEPTH,
  applyLayoutMutation,
  applyReservedInsets,
  clampFloatGeometry,
  computeSafeWorkRect,
  findSpatialNeighbor,
  movePaneElement,
  resetLayoutDelta,
  resizeSplit,
  resolveLayout,
  resolveViewportTier,
  setFloatGeometry,
  setPanePin,
  setSplitCollapsed,
  setTierDelta,
  setZoomedPane,
  validateLayout,
  validateLayoutDelta,
} from '../core/dist/layout.js';
import {
  MountError,
  evalBinding,
  hasProtoKey,
  intersectManifests,
  isProtoKey,
  mountContribution,
  mountDocument,
  sanitizeRecord,
} from '../core/dist/mount.js';
import {
  WidgetError,
  createWidgetRegistry,
  validateWidgetManifest,
  wrapCapabilityState,
} from '../core/dist/widgets.js';

import type { CapabilityManifest, ConfirmIntent } from '../core/doors.ts';
import type { LayoutDocument, LayoutNode } from '../core/layout.ts';
import type { JsonObject, JsonValue, Signal, UiDocument, UiState } from '../core/mount.ts';
import type { ModelContextLike, ModelContextToolDef } from '../core/webmcp/browser.ts';
import type { ServerDriveReply, ServerRelayTransport, TabPresence } from '../shell/webmcp_server.ts';
import type { ResolvedTheme, SandboxFrameRequest } from '../core/widgets.ts';

const {
  MAX_FRAME_DIRECT_TOOLS,
  MAX_FRAME_TOOLS,
  MAX_PROJECTED_TOOLS,
  WebMcpError,
  createWebMcpRegistry,
  isValidToolName,
  sanitizeToolDescription,
  sanitizeToolInput,
  toToolName,
} = await import('../core/webmcp/dist/registry.js');
const { attachBrowserWebMcp } = await import('../core/webmcp/dist/browser.js');
const {
  MAX_INFLIGHT_REQS,
  attachServerWebMcp,
  constantTimeEqual,
  mintTabId,
} = await import('../shell/dist/webmcp_server.js');

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const M2B_SOURCES = [
  ['core/webmcp/registry.ts', 'core/webmcp/dist/registry.js'],
  ['core/webmcp/browser.ts', 'core/webmcp/dist/browser.js'],
  ['shell/webmcp_server.ts', 'shell/dist/webmcp_server.js'],
  ['core/mount.ts', 'core/dist/mount.js'],
  ['core/layout.ts', 'core/dist/layout.js'],
  ['core/widgets.ts', 'core/dist/widgets.js'],
] as const;

// Minimal synchronous DOM fake for deterministic Node tests (real DOM tested in m2b_core_cdp.test.ts).
class FakeElement extends EventTarget {
  readonly nodeType = 1;
  readonly tagName: string;
  readonly ownerDocument: FakeDocument;
  parentElement: FakeElement | null = null;
  children: FakeElement[] = [];
  hidden = false;
  inert = false;
  private readonly attrs = new Map<string, string>();
  readonly style = {
    props: new Map<string, string>(),
    setProperty(k: string, v: string) { this.props.set(k, v); },
    getPropertyValue(k: string) { return this.props.get(k) ?? ''; },
  };
  constructor(tag: string, doc: FakeDocument) {
    super();
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
  }
  get isConnected(): boolean {
    for (let n: FakeElement | null = this; n; n = n.parentElement) if (n === this.ownerDocument.body) return true;
    return false;
  }
  setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
  getBoundingClientRect() { return { x: 0, y: 0, left: 0, top: 0, width: 100, height: 24, right: 100, bottom: 24 }; }
  matches(sel: string): boolean { return sel.split(',').some((p) => { const s = p.trim(); return s.startsWith('[') && s.endsWith(']') ? this.hasAttribute(s.slice(1, -1).split('=')[0]!) : this.tagName === s.toUpperCase(); }); }
  querySelector(sel: string): FakeElement | null { for (const c of this.children) { if (c.matches(sel)) return c; const d = c.querySelector(sel); if (d) return d; } return null; }
  getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
  hasAttribute(k: string): boolean { return this.attrs.has(k); }
  removeAttribute(k: string): void { this.attrs.delete(k); }
  appendChild(c: FakeElement): FakeElement {
    c.remove();
    c.parentElement = this;
    this.children.push(c);
    return c;
  }
  insertBefore(c: FakeElement, ref: FakeElement | null): FakeElement {
    c.remove();
    c.parentElement = this;
    const i = ref ? this.children.indexOf(ref) : -1;
    if (i >= 0) this.children.splice(i, 0, c);
    else this.children.push(c);
    return c;
  }
  replaceChildren(...kids: FakeElement[]): void {
    for (const c of [...this.children]) c.parentElement = null;
    this.children = [];
    for (const c of kids) this.appendChild(c);
  }
  remove(): void {
    if (!this.parentElement) return;
    const i = this.parentElement.children.indexOf(this);
    if (i >= 0) this.parentElement.children.splice(i, 1);
    this.parentElement = null;
  }
  contains(other: unknown): boolean {
    for (let n = other instanceof FakeElement ? other : null; n; n = n.parentElement) if (n === this) return true;
    return false;
  }
  querySelectorAll(sel: string): FakeElement[] {
    const out: FakeElement[] = [];
    const walk = (e: FakeElement): void => {
      if (e.tagName.toLowerCase() === sel.toLowerCase()) out.push(e);
      for (const c of e.children) walk(c);
    };
    for (const c of this.children) walk(c);
    return out;
  }
  focus(): void { this.ownerDocument.activeElement = this; }
}

class FakeDocument extends EventTarget {
  readonly body: FakeElement;
  readonly documentElement: FakeElement;
  activeElement: FakeElement | null = null;
  visibilityState: 'visible' | 'hidden' = 'visible';
  title = 'Test Workspace';
  readonly defaultView = null;
  constructor() {
    super();
    this.documentElement = new FakeElement('html', this);
    this.body = new FakeElement('body', this);
  }
  createElement(tag: string): FakeElement { return new FakeElement(tag, this); }
  querySelector(sel: string): FakeElement | null { return this.body.querySelector(sel); }
  contains(el: unknown): boolean { return this.body.contains(el); }
  querySelectorAll(sel: string): FakeElement[] { return this.body.querySelectorAll(sel); }
}

const asEl = (e: FakeElement): HTMLElement => e as unknown as HTMLElement;
const asDoc = (d: FakeDocument): Document => d as unknown as Document;

function makePane(doc: FakeDocument, paneId: string): FakeElement {
  const el = doc.createElement('div');
  el.setAttribute('data-pane-id', paneId);
  doc.body.appendChild(el);
  return el;
}

function makeFakeState(): {
  state: UiState;
  mutations: unknown[];
  locals: Map<string, JsonValue>;
  tableRows: Record<string, JsonObject[]>;
} {
  const mutations: unknown[] = [];
  const locals = new Map<string, JsonValue>();
  const tableRows: Record<string, JsonObject[]> = { items: [{ id: '1', name: 'Alpha', count: 1200 }, { id: '2', name: 'Beta', count: 50 }] };
  const state: UiState = {
    sync: { value: { storeId: 'main', phase: 'live', lastSeq: 7, pendingCount: 0, conflictCount: 0, unknownCount: 0 }, peek: () => ({ storeId: 'main', phase: 'live', lastSeq: 7, pendingCount: 0, conflictCount: 0, unknownCount: 0 }) },
    node: (id) => ({ value: { id }, peek: () => ({ id }) }),
    row: (t, pk) => ({ value: { table: t, pk }, peek: () => ({ table: t, pk }) }),
    query: (sp) => {
      const items = [{ id: 'n1', tag: sp.tags?.[0] ?? 'none' }];
      return { value: { items, completeness: 'complete' }, peek: () => ({ items, completeness: 'complete' }) };
    },
    queryTable: (sp) => {
      const items = tableRows[sp.table] ?? [];
      return { value: { items, completeness: 'complete' }, peek: () => ({ items, completeness: 'complete' }) };
    },
    async mutate(tx) { mutations.push(tx); return { seq: mutations.length }; },
    local<T extends JsonValue>(scope: 'transient' | 'persisted' | 'url', key: string, fallback: T): Signal<T> {
      const fk = `${scope}:${key}`;
      if (!locals.has(fk)) locals.set(fk, fallback);
      return {
        get value() { return locals.get(fk) as T; },
        peek: () => locals.get(fk) as T,
        set value(v: T) { locals.set(fk, v); },
      };
    },
  };
  return { state, mutations, locals, tableRows };
}

const THEME: { value: ResolvedTheme; peek(): ResolvedTheme } = {
  value: { id: 'paper', scheme: 'light', contrast: 'normal', density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false },
  peek() { return this.value; },
};

const BASE_LAYOUT: LayoutDocument = {
  schemaVersion: 1,
  id: 'default_shell',
  title: 'Default Workspace',
  root: {
    id: 'root',
    tag: 'imp-shell',
    children: [
      { id: 'nav', tag: 'imp-pane', slot: 'topbar', props: { widget: 'shell.topbar', pin: 'viewport' } },
      {
        id: 'main_split',
        tag: 'imp-split',
        slot: 'main',
        props: {
          orientation: 'horizontal',
          sizes: ['220px', '1fr', '360px'],
          minPx: [180, 360, 300],
          collapsible: [true, false, true],
          collapsed: [false, false, true],
          breakpoints: [
            { belowPx: 1120, mode: 'drawer-trail', primary: 'center' },
            { belowPx: 768, mode: 'nav-stack', primary: 'lead' },
          ],
        },
        children: [
          { id: 'lead', tag: 'imp-pane', props: { widget: 'demo.nav' } },
          { id: 'center', tag: 'imp-pane', props: { widget: 'demo.stream' } },
          { id: 'trail', tag: 'imp-pane', props: { widget: 'demo.detail' } },
        ],
      },
      {
        id: 'omni',
        tag: 'imp-pane',
        slot: 'float',
        props: { widget: 'shell.omnibox', anchor: 'bottom-center', offset: [0, 16], width: 'min(680px, 100% - 32px)', pin: 'global' },
      },
    ],
  },
};

function stripCode(src: string): string {
  return src.replace(/("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`)|\/\*[\s\S]*?\*\/|\/\/[^\n]*/g, (_m, s?: string) => s ?? '');
}

describe('clients/web/core/focus.ts — Back dismissal', () => {
  it('dismisses only the topmost overlay and ignores panes', () => {
    resetFocusState();
    const doc = new FakeDocument();
    const mk = () => {
      const el = doc.createElement('div');
      doc.body.appendChild(el);
      return el as unknown as HTMLElement;
    };
    const d = doc as unknown as Document;
    const closed: string[] = [];
    const open = (layer: 'pane' | 'drawer' | 'popover', modal: boolean) => {
      const ac = new AbortController();
      pushFocusScope(mk(), { layer, modal, trap: modal, signal: ac.signal, onDismiss: () => { closed.push(layer); ac.abort(); } });
    };
    try {
      open('pane', false);
      assert.equal(getTopOverlay(d), null);
      assert.equal(dismissTopOverlay(d), false);
      open('popover', false);
      assert.equal(getTopOverlay(d)?.modal, false);
      open('drawer', true);
      assert.equal(getTopOverlay(d)?.modal, true);
      assert.equal(dismissTopOverlay(d), true);
      assert.deepEqual(closed, ['drawer']);
      assert.equal(dismissTopOverlay(d), true);
      assert.deepEqual(closed, ['drawer', 'popover']);
      assert.equal(dismissTopOverlay(d), false);
    } finally {
      resetFocusState();
    }
  });
});

describe('M2b static purity, DAG, prototype hygiene & size discipline', () => {
  it('enforces 0 any/@ts-*/eval/Function/innerHTML/3P/component/domain imports & modelContext isolation', () => {
    let totalLoc = 0;
    const strippedJs: Buffer[] = [];
    for (const [tsRel, jsRel] of M2B_SOURCES) {
      const ts = readFileSync(resolve(UI_DIR, tsRel), 'utf8');
      const code = stripCode(ts);
      totalLoc += ts.split('\n').length - (ts.endsWith('\n') ? 1 : 0);

      assert.doesNotMatch(ts, /@ts-(?:ignore|expect-error|nocheck)/, `${tsRel} has @ts-* directive`);
      assert.doesNotMatch(code, /(?::\s*any\b|\bas\s+any\b|<any>)/, `${tsRel} uses any`);
      assert.doesNotMatch(code, /\beval\s*\(|\bnew\s+Function\b|\.(?:innerHTML|outerHTML)\b|insertAdjacentHTML|document\.write/, `${tsRel} uses unsafe dynamic code/HTML`);
      assert.doesNotMatch(code, /window\.__IMP_|\bfetch\s*\(|new\s+(?:WebSocket|EventSource|XMLHttpRequest)\b/, `${tsRel} leaks global/network`);
      assert.doesNotMatch(code, /\b(?:channels|kanban|observatory|models_widget|feedback_triage|agents_table)\b/i, `${tsRel} leaks domain symbol`);
      if (tsRel !== 'core/webmcp/browser.ts') {
        assert.doesNotMatch(code, /\b(?:modelContext|toolManager)\b/, `${tsRel} must not touch browser WebMCP globals`);
      }
      for (const m of code.matchAll(/\bfrom\s+['"]([^'"]+)['"]/g)) {
        const spec = m[1]!;
        assert.ok(spec.startsWith('./') || spec.startsWith('../'), `${tsRel} imports non-relative 3P/alias module: ${spec}`);
        assert.doesNotMatch(spec, /components|widgets\/|packages|plugins|sdk|assets/, `${tsRel} violates headless core DAG: ${spec}`);
      }

      const js = readFileSync(resolve(UI_DIR, jsRel), 'utf8');
      const body = js.replace(/\/\*[\s\S]*?\*\/|^\s*\/\/.*$/gm, '').split('\n').map((l) => l.trim()).filter(Boolean).join('\n');
      const buf = Buffer.from(body, 'utf8');
      strippedJs.push(buf);
      const gz = gzipSync(buf, { level: 9 }).byteLength;
      assert.ok(gz <= 10 * 1024, `${jsRel} unmangled stripped-gz ${gz}B exceeds 10 KiB (#10g)`);
    }
    assert.ok(totalLoc <= 1650, `combined LOC ${totalLoc} exceeds 1,650`);
    const combinedGz = gzipSync(Buffer.from(strippedJs.map((b) => b.toString('utf8')).join('\n'), 'utf8'), { level: 9 }).byteLength;
    assert.ok(combinedGz <= 28 * 1024, `combined unmangled stripped-gz ${combinedGz}B exceeds 28 KiB (#10g slice)`);
  });
});

describe('Edge Case #1: webmcp/registry.ts <= 32-tool cap, priority/modal gating & taint clamping', () => {
  it('projects <= 32 tools deterministically from 55 active commands/drivables, preserves meta-tools, and reaches overflow via act/call', async () => {
    resetFocusState();
    const doc = new FakeDocument();
    const disp = createDispatcher();
    const ac = new AbortController();
    const p1 = makePane(doc, 'p1');
    const p2 = makePane(doc, 'p2');
    const hidden = makePane(doc, 'p_hidden');
    hidden.hidden = true;
    const inertPane = makePane(doc, 'p_inert');
    inertPane.inert = true;

    let activePane = 'p1';
    const reg = createWebMcpRegistry({
      dispatcher: disp,
      getTabId: () => 'tab_1',
      getView: () => 'main',
      getActivePaneId: () => activePane,
      document: asDoc(doc),
    });

    // Core workspace commands (bucket 0, capped at <= 6).
    for (const cid of ['layout.switch_view', 'layout.focus', 'layout.split', 'layout.resize', 'layout.zoom', 'ui.undo']) {
      reg.registerCommand({ id: cid, title: cid, description: `Core ${cid}`, door: 'two-way', capabilities: ['ui.layout'], run: () => cid }, { source: 'shell', signal: ac.signal });
    }
    // Explicitly hidden from WebMCP — must never project or be agent-callable.
    reg.registerCommand({ id: 'secret.internal', title: 'Secret', description: 'Internal only', door: 'read', capabilities: ['ui.read'], expose: { webmcp: 'never' }, run: () => 'leak' }, { scope: asEl(p1), priority: 9999, signal: ac.signal });
    // Hidden & inert pane commands — must project 0 tools.
    reg.registerCommand({ id: 'hidden.cmd', title: 'Hidden', description: 'Hidden', door: 'read', capabilities: ['ui.read'], run: () => 1 }, { scope: asEl(hidden), priority: 999, signal: ac.signal });
    reg.registerCommand({ id: 'inert.cmd', title: 'Inert', description: 'Inert', door: 'read', capabilities: ['ui.read'], run: () => 1 }, { scope: asEl(inertPane), priority: 999, signal: ac.signal });

    // Register 55 active commands across p1 (35) and p2 (20), including high-priority tools + drivables.
    for (let i = 0; i < 30; i++) {
      const id = `alpha.cmd_${String(i).padStart(2, '0')}`;
      reg.registerCommand({
        id, title: id, description: `Run ${id}`,
        door: i % 3 === 0 ? 'read' : 'two-way',
        capabilities: i % 3 === 0 ? ['ui.read'] : ['ui.select'],
        run: (args) => ({ id, args }),
      }, { scope: asEl(p1), priority: i === 5 ? 500 : 10, signal: ac.signal });
    }
    for (let i = 0; i < 5; i++) {
      const el = doc.createElement('div');
      p1.appendChild(el);
      const id = `drv.act_${i}`;
      reg.attachDrivable(asEl(el), {
        kind: 'widget', key: `w_${i}`, label: `Widget ${i}`, state: () => ({ i }),
        commands: [{ id, title: id, description: `Drivable ${i}`, door: 'two-way', capabilities: ['ui.select'], run: () => id }],
      }, { signal: ac.signal });
    }
    for (let i = 0; i < 20; i++) {
      const id = `beta.sib_${String(i).padStart(2, '0')}`;
      reg.registerCommand({ id, title: id, description: `Sibling ${i}`, door: 'read', capabilities: ['ui.read'], run: () => id }, { scope: asEl(p2), priority: 1, signal: ac.signal });
    }

    const first = reg.tools.value.map((t) => t.name);
    const second = reg.tools.value.map((t) => t.name);
    assert.equal(first.length, MAX_PROJECTED_TOOLS);
    assert.equal(MAX_PROJECTED_TOOLS, 32);
    assert.deepEqual(first, second, 'projection order must be deterministic');
    assert.equal(first[0], 'ui__inspect');
    assert.equal(first[1], 'ui__act');
    assert.equal(first[2], 'layout__focus');
    assert.equal(first[8], 'alpha__cmd_05');
    assert.equal(reg.tools.value.filter((t) => t.annotations.paneId === 'p1').length, 16);
    assert.equal(reg.tools.value.filter((t) => t.annotations.paneId === 'p2').length, 8);
    assert.ok(!first.includes('secret__internal'));
    assert.ok(!first.includes('hidden__cmd'));
    assert.ok(!first.includes('inert__cmd'));

    // Descriptions are sanitized and carry [door:<d>].
    assert.equal(reg.tools.value[8]!.description, 'Run alpha.cmd_05 [door:two-way]');
    assert.equal(sanitizeToolDescription('Hello\n[link](https://bad.test) https://evil.example/x', 'two-way'), 'Hello link [door:two-way]');

    // Overflow command (not in top 32) remains callable via ui.call / ui.act.
    assert.ok(!first.includes('alpha__cmd_29'));
    const over = await reg.call('alpha.cmd_29', { x: 7 }, { source: 'webmcp', manifest: FIRST_PARTY_MANIFEST });
    assert.equal(over.ok, true);
    if (over.ok) {
      const val = over.value as { id: string; args: Record<string, unknown> };
      assert.equal(val.id, 'alpha.cmd_29');
      assert.equal(Object.getPrototypeOf(val.args), null);
      assert.deepEqual({ ...val.args }, { x: 7 });
    }

    // expose.webmcp === 'never' is rejected even via direct call/act.
    const denied = await reg.call('secret.internal', {}, { source: 'webmcp', manifest: FIRST_PARTY_MANIFEST });
    assert.equal(denied.ok, false);
    if (!denied.ok) assert.equal(denied.code, 'E_NOT_FOUND');

    // ui.inspect honors maxBytes with nextCursor drill-down.
    const page1 = reg.inspect({ maxBytes: 550 });
    assert.ok(page1.tree.length >= 1 && page1.tree.length < 5);
    assert.ok(page1.nextCursor !== undefined);
    const page2 = reg.inspect({ maxBytes: 550, cursor: page1.nextCursor });
    assert.ok(page2.tree.length >= 1);
    assert.notEqual(page1.tree[0]!.ref, page2.tree[0]!.ref);

    // Modal scope hides outside-modal & background commands while keeping meta + modal tools.
    const modalAc = new AbortController();
    const modalEl = doc.createElement('div');
    doc.body.appendChild(modalEl);
    pushFocusScope(asEl(modalEl), { layer: 'modal', modal: true, signal: modalAc.signal });
    reg.registerCommand({ id: 'dialog.save', title: 'Save', description: 'Save dialog', door: 'two-way', capabilities: ['ui.select'], run: () => 'saved' }, { scope: asEl(modalEl), signal: modalAc.signal });

    // Blocking confirm-gate modal (layer: 'confirm', modal: true) suppresses confirm tools AND all
    // global, background, and underlying-modal tools — leaving strictly ['ui__inspect', 'ui__act'].
    const confirmAc = new AbortController();
    const confirmEl = doc.createElement('div');
    doc.body.appendChild(confirmEl);
    pushFocusScope(asEl(confirmEl), { layer: 'confirm', modal: true, signal: confirmAc.signal });
    reg.registerCommand({ id: 'confirm.approve', title: 'Approve', description: 'Never expose', door: 'one-way', capabilities: ['ui.select'], confirm: () => ({ title: 'A', summary: 'B' }), run: () => 'bad' }, { scope: asEl(confirmEl), signal: confirmAc.signal });
    assert.deepEqual(reg.tools.value.map((t) => t.name), ['ui__inspect', 'ui__act']);
    for (const blocked of ['confirm.approve', 'dialog.save', 'layout.zoom', 'alpha.cmd_01']) {
      const r = await reg.call(blocked, {}, { source: 'webmcp', manifest: FIRST_PARTY_MANIFEST });
      assert.equal(r.ok, false, `${blocked} must be blocked while confirm modal is open`);
      if (!r.ok) assert.equal(r.code, 'E_NOT_FOUND');
    }
    confirmAc.abort();

    const modalNames = reg.tools.value.map((t) => t.name);
    assert.deepEqual(modalNames, ['ui__inspect', 'ui__act', 'dialog__save']);
    const bgBlocked = await reg.call('alpha.cmd_01', {}, { source: 'webmcp', manifest: FIRST_PARTY_MANIFEST });
    assert.equal(bgBlocked.ok, false);
    modalAc.abort();

    // aria-hidden="true" (self or ancestor) excludes tools from projection and blocks execution.
    const ariaWrap = makePane(doc, 'p_aria');
    ariaWrap.setAttribute('aria-hidden', 'true');
    const ariaChild = doc.createElement('div');
    ariaWrap.appendChild(ariaChild);
    reg.registerCommand({ id: 'aria.secret', title: 'Hidden', description: 'Hidden', door: 'read', capabilities: ['ui.read'], run: () => 'nope' }, { scope: asEl(ariaChild), priority: 9999, signal: ac.signal });
    assert.equal(reg.tools.value.some((t) => t.name === 'aria__secret'), false);
    const ariaCall = await reg.call('aria.secret', {}, { source: 'webmcp', manifest: FIRST_PARTY_MANIFEST });
    assert.equal(ariaCall.ok, false);
    if (!ariaCall.ok) assert.equal(ariaCall.code, 'E_NOT_FOUND');

    // Frame tools cap (<= 8 direct/frame, <= 16 total/frame) + doorFloor + untrusted description sanitization.
    const frameSpecs = Array.from({ length: 10 }, (_, i) => ({
      name: `t${i}`, description: `Frame tool ${i} https://evil.example/inject\n[click](https://bad.test)`,
      door: 'read' as const, doorFloor: i === 0 ? ('two-way' as const) : ('read' as const),
      capabilities: ['ui.read' as const], run: () => i,
    }));
    const p3 = makePane(doc, 'p3');
    activePane = 'p3';
    const fAc = new AbortController();
    const fNames = reg.registerFrameTools(asEl(p3), 'f1', frameSpecs, fAc.signal);
    assert.equal(fNames.length, 10);
    assert.equal(MAX_FRAME_DIRECT_TOOLS, 8);
    assert.equal(MAX_FRAME_TOOLS, 16);
    assert.equal(reg.tools.value.filter((t) => t.annotations.source === 'frame').length, 8);
    const ft0 = reg.tools.value.find((t) => t.name === 'pane_f1_t0')!;
    assert.equal(ft0.annotations.door, 'two-way');
    assert.equal(ft0.description, 'Frame tool 0 click [door:two-way]');
    // Overflow frame tool #9 (not in direct 8) still callable via registry.call / ui__act!
    const ft9 = await reg.call('pane_f1_t9', {}, { source: 'webmcp', manifest: FIRST_PARTY_MANIFEST });
    assert.equal(ft9.ok, true);
    if (ft9.ok) assert.equal(ft9.value, 9);
    assert.throws(() => reg.registerFrameTools(asEl(p3), 'f1', frameSpecs, fAc.signal), (e: unknown) => e instanceof WebMcpError && e.code === 'E_FRAME_TOOL_LIMIT');
    fAc.abort();

    assert.throws(() => toToolName('Bad.Name'), WebMcpError);
    assert.throws(() => reg.registerCommand({ id: 'ui.inspect', title: 'X', description: 'X', door: 'read', capabilities: ['ui.read'], run: () => 1 }, { signal: ac.signal }), (e: unknown) => e instanceof WebMcpError && e.code === 'E_TOOL_NAME_COLLISION');
    ac.abort();
    assert.deepEqual(reg.tools.value.map((t) => t.name), ['ui__inspect', 'ui__act']);
  });

  it('clamps projected tools and execution to strict read-only on taint — including mid-confirm taint flip', async () => {
    resetFocusState();
    const doc = new FakeDocument();
    const seal = createConfirmSeal();
    let pendingConfirm: ((ok: boolean) => void) | null = null;
    seal.seal((_intent: ConfirmIntent) => new Promise<boolean>((r) => { pendingConfirm = r; }));
    const disp = createDispatcher({ confirmSeal: seal });
    const ac = new AbortController();
    const pane = makePane(doc, 'p1');
    const reg = createWebMcpRegistry({ dispatcher: disp, getActivePaneId: () => 'p1', document: asDoc(doc) });

    let tainted = false;
    let sideEffects = 0;
    const feedEl = doc.createElement('div');
    pane.appendChild(feedEl);
    const handle = reg.attachDrivable(asEl(feedEl), {
      kind: 'feed', key: 'feed', label: 'Feed', state: () => ({ items: 2 }),
      tainted: () => tainted,
      commands: [
        { id: 'feed.read', title: 'Read', description: 'Read', door: 'read', capabilities: ['ui.read'], run: () => 'ok' },
        { id: 'feed.edit', title: 'Edit', description: 'Edit', door: 'two-way', capabilities: ['ui.select'], run: () => { sideEffects++; return 'edited'; } },
        { id: 'feed.purge', title: 'Purge', description: 'Purge', door: 'one-way', capabilities: ['ui.select'], confirm: () => ({ title: 'Purge', summary: 'Delete all', tone: 'danger' }), run: () => { sideEffects++; return 'purged'; } },
      ],
    }, { signal: ac.signal });

    // Also attach a sibling one-way command to test sibling mid-confirm taint flip!
    const sibEl = doc.createElement('div');
    pane.appendChild(sibEl);
    reg.attachDrivable(asEl(sibEl), {
      kind: 'controls', key: 'controls', label: 'Controls', state: () => ({}),
      commands: [{
        id: 'controls.nuke', title: 'Nuke', description: 'Nuke', door: 'one-way', capabilities: ['ui.select'],
        confirm: () => ({ title: 'Nuke', summary: 'Irreversible', tone: 'danger' }),
        run: () => { sideEffects++; return 'nuked'; },
      }],
    }, { signal: ac.signal });

    assert.equal(reg.tools.value.length, 6);

    // Start one-way call on clean sibling, then flip feed tainted MID-CONFIRM before user approves!
    const inflight = reg.act({ key: 'controls', command: 'controls.nuke', expectEpoch: 1 }, { source: 'webmcp', manifest: FIRST_PARTY_MANIFEST });
    await new Promise<void>((r) => setTimeout(r, 0));
    assert.ok(pendingConfirm !== null, 'confirm dialog opened');
    tainted = true;
    reg.refresh();

    // Projected tools immediately drop every two-way and one-way tool; ui__act stays pinned with non-readonly hints (clients/web/SPEC.md).
    assert.deepEqual(reg.tools.value.map((t) => t.name), ['ui__inspect', 'ui__act', 'feed__read']);
    assert.ok(reg.tools.value.every((t) => t.annotations.door === 'read' && (t.name === 'ui__act' ? !t.annotations.readOnlyHint && !t.annotations.idempotentHint : t.annotations.readOnlyHint)));
    assert.equal(reg.inspect().surfaceTainted, true);

    // User clicks Confirm after taint flip -> still blocked with E_TAINT_BLOCKED & 0 side effects!
    pendingConfirm!(true);
    const midRes = await inflight;
    assert.equal(midRes.ok, false);
    if (!midRes.ok) assert.equal(midRes.code, 'E_TAINT_BLOCKED');
    assert.equal(sideEffects, 0);

    // Pillar 3 (QW-7): verify createWebMcpRegistry avoids sync drv.enumerate() and layout reads
    // when checking taint on clean surfaces (and defers build until read/subscribed).
    {
      const cDoc = new FakeDocument();
      const cPane = makePane(cDoc, 'p1');
      let styleCalls = 0, stateCalls = 0, isT = false;
      (cDoc as unknown as { defaultView: Record<string, unknown> }).defaultView = {
        getComputedStyle: () => { styleCalls++; return { display: 'block', visibility: 'visible' }; },
      };
      const cAc = new AbortController();
      const cReg = createWebMcpRegistry({ dispatcher: createDispatcher(), getActivePaneId: () => 'p1', document: asDoc(cDoc) });
      const cEl = cDoc.createElement('div');
      cPane.appendChild(cEl);
      cReg.attachDrivable(asEl(cEl), {
        kind: 'clean', key: 'clean', label: 'Clean',
        state: () => { stateCalls++; return { ok: true }; },
        tainted: () => isT,
        commands: [{ id: 'clean.write', title: 'W', description: 'W', door: 'two-way', capabilities: ['ui.select'], run: () => 'ok' }],
      }, { signal: cAc.signal });
      assert.equal(styleCalls, 0, 'attachDrivable with 0 subscribers must not force getComputedStyle');
      assert.equal(stateCalls, 0, 'attachDrivable must not call drv.enumerate()/state()');
      assert.ok(cReg.tools.value.some((t) => t.name === 'clean__write'));
      assert.equal(stateCalls, 0, 'tools projection taint check must not call drv.enumerate()/state()');
      isT = true;
      assert.equal(cReg.tools.value.some((t) => t.name === 'clean__write'), false, 'tainted surface still clamps write tools');
      assert.equal(stateCalls, 0, 'tainted check still avoids drv.enumerate()/state()');
      cAc.abort();
    }

    // Direct two-way & one-way execution blocked while read succeeds.
    const twoWay = await reg.act({ ref: handle.ref, command: 'feed.edit', expectEpoch: 1 }, { source: 'webmcp', manifest: FIRST_PARTY_MANIFEST });
    assert.equal(twoWay.ok, false);
    if (!twoWay.ok) assert.equal(twoWay.code, 'E_TAINT_BLOCKED');
    const oneWay = await reg.call('feed.purge', {}, { source: 'webmcp', manifest: FIRST_PARTY_MANIFEST });
    assert.equal(oneWay.ok, false);
    if (!oneWay.ok) assert.equal(oneWay.code, 'E_TAINT_BLOCKED');
    const readOk = await reg.call('feed__read', {}, { source: 'webmcp', manifest: FIRST_PARTY_MANIFEST });
    assert.equal(readOk.ok, true);
    assert.equal(sideEffects, 0);
    ac.abort();
  });
});

describe('Edge Case #2: shell/webmcp_server.ts reply_nonce, expectEpoch, E_HUMAN_ACTIVE & stopAgentDriving', () => {
  it('fails closed on bad/replayed nonce or tab, returns E_STALE_TARGET + snapshot, enforces E_HUMAN_ACTIVE per pane, and emits terminal E_ABORTED on stopAgentDriving', async () => {
    resetFocusState();
    const doc = new FakeDocument();
    let clock = 10_000;
    const disp = createDispatcher({ now: () => clock });
    const ac = new AbortController();
    const p1 = makePane(doc, 'p1');
    const p2 = makePane(doc, 'p2');
    const reg = createWebMcpRegistry({ dispatcher: disp, getTabId: () => 'tab_alpha', getActivePaneId: () => 'p1', document: asDoc(doc) });

    let writes = 0;
    const h1 = reg.attachDrivable(asEl(p1), {
      kind: 'editor', key: 'editor', label: 'Editor', state: () => ({ rev: writes }),
      commands: [
        { id: 'editor.read', title: 'Read', description: 'Read', door: 'read', capabilities: ['ui.read'], run: () => ({ rev: writes }) },
        { id: 'editor.write', title: 'Write', description: 'Write', door: 'two-way', capabilities: ['ui.select'], run: () => ({ rev: ++writes }) },
        {
          id: 'editor.slow', title: 'Slow', description: 'Long op', door: 'two-way', capabilities: ['ui.select'],
          run: (_a, ctx) => new Promise((res) => { ctx.signal.addEventListener('abort', () => res('aborted'), { once: true }); }),
        },
      ],
    }, { signal: ac.signal });
    const h2 = reg.attachDrivable(asEl(p2), {
      kind: 'side', key: 'side', label: 'Side', state: () => ({ ok: true }),
      commands: [{ id: 'side.toggle', title: 'Toggle', description: 'Toggle', door: 'two-way', capabilities: ['ui.select'], run: () => 'toggled' }],
    }, { signal: ac.signal });

    const presences: TabPresence[] = [];
    const replies: ServerDriveReply[] = [];
    const transport: ServerRelayTransport = {
      announce(p) { presences.push(p); },
      subscribe() {},
      reply(r) { replies.push(r); },
    };
    const bridge = attachServerWebMcp({
      registry: reg, transport, dispatcher: disp, tabId: 'tab_alpha',
      signal: ac.signal, now: () => clock, document: asDoc(doc),
    });
    assert.equal(bridge.tabId, 'tab_alpha');
    assert.equal(presences.length, 1);
    assert.match(mintTabId(), /^tab_[0-9a-f]{32}$/);
    assert.equal(constantTimeEqual('nonce_1234567890ab', 'nonce_1234567890ab'), true);
    assert.equal(constantTimeEqual('nonce_1234567890ab', 'nonce_1234567890ac'), false);
    assert.equal(constantTimeEqual('short', 'short_with_suffix'), false);

    // Fail-closed correlation/tab/nonce/replay/proto-key checks (0 replies emitted).
    const r0 = await bridge.handleRequest({ tab_id: 'tab_alpha', reply_nonce: 'nonce_0000000000000001', kind: 'state' });
    assert.deepEqual(r0, { accepted: false, code: 'E_BAD_REQUEST' });
    const r1 = await bridge.handleRequest({ req_id: 'req-1', tab_id: 'tab_alpha', kind: 'state' });
    assert.deepEqual(r1, { accepted: false, code: 'E_BAD_NONCE' });
    const r2 = await bridge.handleRequest({ req_id: 'req-1', tab_id: 'tab_alpha', reply_nonce: 'short', kind: 'state' });
    assert.deepEqual(r2, { accepted: false, code: 'E_BAD_NONCE' });
    const r3 = await bridge.handleRequest({ req_id: 'req-1', tab_id: 'tab_other', reply_nonce: 'nonce_0000000000000001', kind: 'state' });
    assert.deepEqual(r3, { accepted: false, code: 'E_TAB_MISMATCH' });
    const rProto = await bridge.handleRequest(JSON.parse('{"req_id":"req-p","tab_id":"tab_alpha","reply_nonce":"nonce_0000000000000099","kind":"state","__proto__":{"x":1}}'));
    assert.deepEqual(rProto, { accepted: false, code: 'E_BAD_REQUEST' });
    assert.equal(replies.length, 0);

    // Valid call echoes reply_nonce; replaying req_id or reply_nonce fails closed.
    const nonceOk = 'nonce_valid_0000000001';
    const okTools = await bridge.handleRequest({ req_id: 'req-ok', tab_id: 'tab_alpha', reply_nonce: nonceOk, kind: 'tools' });
    assert.equal(okTools.accepted, true);
    if (okTools.accepted) assert.equal(okTools.reply.reply_nonce, nonceOk);
    const replay = await bridge.handleRequest({ req_id: 'req-ok2', tab_id: 'tab_alpha', reply_nonce: nonceOk, kind: 'tools' });
    assert.deepEqual(replay, { accepted: false, code: 'E_REPLAYED_REQ' });

    // Stale or missing expectEpoch -> E_STALE_TARGET + fresh snapshot + reply_nonce + 0 side effects.
    h1.bumpEpoch(); // stateEpoch is now 2
    const stale = await bridge.handleRequest({
      req_id: 'req-stale', tab_id: 'tab_alpha', reply_nonce: 'nonce_stale_0000000002',
      kind: 'call', tool: 'editor.write', ref: h1.ref, expect_epoch: 1,
    });
    assert.equal(stale.accepted, true);
    if (stale.accepted) {
      assert.equal(stale.reply.ok, false);
      assert.equal(stale.reply.code, 'E_STALE_TARGET');
      assert.equal(stale.reply.reply_nonce, 'nonce_stale_0000000002');
      assert.equal((stale.reply.snapshot as { stateEpoch: number }).stateEpoch, 2);
    }
    assert.equal(writes, 0);

    // Active human typing in p1 blocks non-read call in p1 with E_HUMAN_ACTIVE, while p1 read & p2 write succeed!
    disp.noteHumanInput('p1');
    const busy = await bridge.handleRequest({
      req_id: 'req-busy', tab_id: 'tab_alpha', reply_nonce: 'nonce_busy_00000000003',
      kind: 'call', tool: 'editor.write', ref: h1.ref, expect_epoch: 2,
    });
    assert.equal(busy.accepted && busy.reply.code, 'E_HUMAN_ACTIVE');
    assert.equal(busy.accepted && busy.reply.reply_nonce, 'nonce_busy_00000000003');
    assert.equal(writes, 0);

    const readDuringHuman = await bridge.handleRequest({
      req_id: 'req-read', tab_id: 'tab_alpha', reply_nonce: 'nonce_read_00000000004',
      kind: 'call', tool: 'editor.read', ref: h1.ref,
    });
    assert.equal(readDuringHuman.accepted && readDuringHuman.reply.ok, true);

    const sibDuringHuman = await bridge.handleRequest({
      req_id: 'req-sib', tab_id: 'tab_alpha', reply_nonce: 'nonce_sib__00000000005',
      kind: 'call', tool: 'side.toggle', ref: h2.ref, expect_epoch: 1,
    });
    assert.equal(sibDuringHuman.accepted && sibDuringHuman.reply.ok, true);

    // Advance past 3s human-active window; start in-flight call & abort with stopAgentDriving -> terminal E_ABORTED reply.
    clock += 4_000;
    assert.equal(MAX_INFLIGHT_REQS, 8);
    const beforeCount = replies.length;
    const slowP = bridge.handleRequest({
      req_id: 'req-slow', tab_id: 'tab_alpha', reply_nonce: 'nonce_slow_00000000006',
      kind: 'call', tool: 'editor.slow', ref: h1.ref, expect_epoch: 2,
    });
    await Promise.resolve();
    assert.equal(bridge.inflightCount(), 1);
    assert.ok(bridge.stopAgentDriving(true) >= 1);
    const aborted = await slowP;
    assert.equal(aborted.accepted, true);
    if (aborted.accepted) {
      assert.equal(aborted.reply.ok, false);
      assert.equal(aborted.reply.code, 'E_ABORTED');
      assert.equal(aborted.reply.reply_nonce, 'nonce_slow_00000000006');
      assert.equal(typeof aborted.reply.client_op_id, 'string');
    }
    assert.equal(replies.length, beforeCount + 1);
    assert.equal(bridge.isPaused(), true);
    ac.abort();
  });
});

describe('Edge Case #3: webmcp/browser.ts navigator.modelContext lifecycle & prototype hygiene', () => {
  it('no-ops cleanly when absent/insecure, syncs differentially without duplicate throws, applies session taint, rejects proto collisions, and unregisters 100% on abort', async () => {
    resetFocusState();
    const doc = new FakeDocument();
    const disp = createDispatcher();
    const ac = new AbortController();
    const pane = makePane(doc, 'p1');
    const reg = createWebMcpRegistry({ dispatcher: disp, getActivePaneId: () => 'p1', document: asDoc(doc) });

    // Feature-detected no-op when absent or non-secure.
    const noop1 = attachBrowserWebMcp(reg, { signal: ac.signal, isSecureContext: true, context: null });
    assert.equal(noop1.active, false);
    assert.deepEqual(noop1.registeredNames(), []);
    const live = new Map<string, ModelContextToolDef>();
    const mockCtx: ModelContextLike = {
      registerTool(def) {
        if (live.has(def.name)) throw new Error(`duplicate registerTool: ${def.name}`);
        live.set(def.name, def);
        return () => { live.delete(def.name); };
      },
    };
    const noop2 = attachBrowserWebMcp(reg, { signal: ac.signal, isSecureContext: false, context: mockCtx });
    assert.equal(noop2.active, false);
    assert.equal(live.size, 0);

    // Active registration + differential microtask sync across mount/unmount without duplicate throws.
    const handle = attachBrowserWebMcp(reg, { signal: ac.signal, isSecureContext: true, context: mockCtx });
    assert.equal(handle.active, true);
    assert.deepEqual([...live.keys()], ['ui__inspect', 'ui__act']);

    const w1 = new AbortController();
    const w2 = new AbortController();
    reg.registerCommand({ id: 'note.list', title: 'List', description: 'List', door: 'read', capabilities: ['ui.read'], run: () => ['a'] }, { scope: asEl(pane), signal: w1.signal });
    reg.registerCommand({ id: 'note.save', title: 'Save', description: 'Save', door: 'two-way', capabilities: ['ui.select'], run: (a) => a }, { scope: asEl(pane), signal: w2.signal });
    await new Promise<void>((r) => queueMicrotask(r));
    assert.deepEqual([...live.keys()].sort(), ['note__list', 'note__save', 'ui__act', 'ui__inspect']);

    // Prototype key rejection on tool names & args.
    for (const bad of ['__proto__', 'constructor', 'prototype', 'toString', 'valueOf', 'hasOwnProperty']) {
      assert.equal(isProtoKey(bad), true);
      assert.equal(isValidToolName(bad), false);
      assert.throws(() => toToolName(bad));
    }
    assert.equal(sanitizeToolInput(JSON.parse('{"__proto__":{"polluted":true}}')), null);
    assert.equal(sanitizeToolInput({ constructor: 'x' }), null);
    assert.equal(sanitizeToolInput({ toString: 'x' }), null);
    assert.equal(sanitizeToolInput({ nested: [{ prototype: 1 }] }), null);
    const clean = sanitizeToolInput({ title: 'ok', n: 3 });
    assert.ok(clean && Object.getPrototypeOf(clean) === null);

    const badCall = await live.get('note__save')!.execute(JSON.parse('{"__proto__":{"p":1}}'));
    assert.equal(badCall.ok, false);
    if (!badCall.ok) assert.equal(badCall.code, 'E_INVALID_ARGS');
    const badCall2 = await live.get('note__save')!.execute({ toString: 1 });
    assert.equal(badCall2.ok, false);
    if (!badCall2.ok) assert.equal(badCall2.code, 'E_INVALID_ARGS');

    // Reading a tainted surface via ui__inspect marks browser-agent session sticky-tainted & drops write tools.
    const tAc = new AbortController();
    const tEl = doc.createElement('div');
    pane.appendChild(tEl);
    reg.attachDrivable(asEl(tEl), { kind: 'ext', label: 'External', state: () => ({}), tainted: () => true }, { signal: tAc.signal });
    const insp = await live.get('ui__inspect')!.execute({});
    assert.equal(insp.ok, true);
    assert.equal(handle.isSessionTainted(), true);
    tAc.abort(); // even after tainted node unmounts, session taint stays sticky until clearSessionTaint()!
    await new Promise<void>((r) => queueMicrotask(r));
    assert.ok(!live.has('note__save'));
    assert.ok(live.has('note__list'));

    handle.clearSessionTaint();
    assert.ok(live.has('note__save'));
    w1.abort();
    await new Promise<void>((r) => queueMicrotask(r));
    assert.ok(!live.has('note__list') && live.has('note__save'));

    // AbortSignal unregisters 100% of tools.
    ac.abort();
    assert.equal(handle.active, false);
    assert.equal(live.size, 0);
    assert.deepEqual(handle.registeredNames(), []);
    assert.equal(sanitizeToolDescription('hello', 'read'), 'hello [door:read]');
  });
});

describe('Edge Case #4: mount.ts & widgets.ts capability isolation, rollback, taint & 2-tier host', () => {
  it('denies undeclared state.write:foo and first-party mounts (E_CAPABILITY_DENIED), rolls back throwing contributions with 0 orphans while siblings stay healthy, and tears down cleanly', async () => {
    resetFocusState();
    const doc = new FakeDocument();
    const hostAc = new AbortController();
    const disp = createDispatcher();
    const drv = createDrivableRegistry(disp);
    const keys = createKeyEngine({ signal: hostAc.signal, onDispatch: () => {} });
    const reg = createWebMcpRegistry({ dispatcher: disp, drivables: drv, getActivePaneId: () => 'main', document: asDoc(doc) });
    const slotMain = makePane(doc, 'main');
    const { state, mutations } = makeFakeState();
    const errors: string[] = [];

    const host = {
      signal: hostAc.signal,
      hostManifest: { capabilities: ['ui.read', 'ui.select', 'state.read'] as const, reads: ['items'] as const },
      allowFirstParty: false,
      dispatcher: disp, keys, drivables: drv, webmcp: reg,
      slots: { main: asEl(slotMain) }, state,
      onError: (_e: unknown, id: string) => errors.push(id),
    };

    // 1. Contribution attempting first-party mount without permission -> E_CAPABILITY_DENIED.
    await assert.rejects(
      () => mountContribution({ id: 'unauth_fp', trust: 'first-party', manifest: { capabilities: ['ui.read'] }, mount() {} }, host),
      (e: unknown) => e instanceof MountError && e.code === 'E_CAPABILITY_DENIED',
    );

    // 2. Contribution attempting state.write:foo command without declaring/owning it -> E_CAPABILITY_DENIED.
    await assert.rejects(
      () => mountContribution({
        id: 'bad_writer', manifest: { capabilities: ['ui.read'] },
        mount(ctx) {
          ctx.registerCommand({ id: 'foo.write', title: 'Write', description: 'Write', door: 'two-way', capabilities: ['state.write:foo'], run: () => 1 });
        },
      }, host),
      (e: unknown) => e instanceof MountError && e.code === 'E_CAPABILITY_DENIED',
    );
    assert.equal(disp.resolveCommand('foo.write', null), null);

    // 3. Healthy sibling mounts first, then faulty contribution registers command/key/drivable/slot and throws -> 0 orphans, sibling intact!
    const sibling = await mountContribution({
      id: 'healthy_sib',
      manifest: { capabilities: ['ui.read', 'ui.select', 'state.read'], reads: ['items'] },
      mount(ctx) {
        assert.notEqual(ctx.state, state, 'never passes raw host state');
        ctx.registerCommand({ id: 'sib.ping', title: 'Ping', description: 'Ping', door: 'read', capabilities: ['ui.read'], run: () => 'pong' }, { scope: asEl(slotMain) });
        ctx.registerKeybinding({ chord: 'Mod+Shift+k', command: 'sib.ping', description: 'Ping' });
        const el = doc.createElement('div');
        ctx.mountSlot('main', asEl(el));
        ctx.attachDrivable(asEl(el), { kind: 'card', key: 'sib_card', label: 'Sibling', state: () => ({ ok: true }) });
      },
    }, host);

    let cleanupCalled = 0;
    await assert.rejects(
      () => mountContribution({
        id: 'faulty_contrib',
        manifest: { capabilities: ['ui.read', 'ui.select'] },
        mount(ctx) {
          ctx.signal.addEventListener('abort', () => { cleanupCalled++; }, { once: true });
          ctx.registerCommand({ id: 'faulty.cmd', title: 'F', description: 'F', door: 'two-way', capabilities: ['ui.select'], run: () => 1 }, { scope: asEl(slotMain) });
          ctx.registerKeybinding({ chord: 'Mod+Shift+j', command: 'faulty.cmd', description: 'Faulty' });
          const el = doc.createElement('div');
          ctx.mountSlot('main', asEl(el));
          ctx.attachDrivable(asEl(el), { kind: 'card', key: 'faulty_card', label: 'Faulty', state: () => ({}) });
          throw new Error('boom during mount');
        },
      }, host),
      (e: unknown) => e instanceof MountError && e.code === 'E_MOUNT_FAILED',
    );
    assert.equal(cleanupCalled, 1);
    assert.equal(disp.resolveCommand('faulty.cmd', asEl(slotMain)), null);
    assert.equal(keys.chordsFor('faulty.cmd').length, 0);
    assert.equal(drv.enumerate({ key: 'faulty_card' }).length, 0);
    assert.ok(!reg.tools.value.some((t) => t.name === 'faulty__cmd'));
    assert.equal(slotMain.children.length, 1);
    assert.ok(errors.includes('faulty_contrib'));

    // Healthy sibling still works 100%, then unmounts with 0 leaks.
    const ping = await disp.dispatch('sib.ping', {}, { source: 'pointer', target: asEl(slotMain) });
    assert.equal(ping.ok && ping.value, 'pong');
    assert.equal(keys.chordsFor('sib.ping').length, 1);
    assert.equal(drv.enumerate({ key: 'sib_card' }).length, 1);
    sibling.unmount();
    assert.equal(sibling.isActive(), false);
    assert.equal(disp.resolveCommand('sib.ping', asEl(slotMain)), null);
    assert.equal(keys.chordsFor('sib.ping').length, 0);
    assert.equal(drv.enumerate().length, 0);
    assert.equal(slotMain.children.length, 0);
    assert.equal(mutations.length, 0);
    hostAc.abort();
  });

  it('enforces 2-tier WidgetTrust, capability-wrapped state, clampTaintedManifest, slot ordering, frame hook & hot-reload, plus mountDocument/UiPatch/evalBinding', async () => {
    const doc = new FakeDocument();
    const ac = new AbortController();
    const disp = createDispatcher();
    const { state, mutations, locals } = makeFakeState();
    const frames: SandboxFrameRequest[] = [];

    // Manifest validation: sandboxed denies module, agent.spawn, shell, wildcard scopes & proto keys.
    assert.equal(validateWidgetManifest({ schemaVersion: 1, kind: 'ext.bad', title: 'Bad', mode: 'module', capabilities: { capabilities: ['ui.read'] } }, 'sandboxed').code, 'E_TRUST_DENIED');
    assert.equal(validateWidgetManifest({ schemaVersion: 1, kind: 'ext.sh', title: 'Sh', mode: 'frame', entry: 'index.js', capabilities: { capabilities: ['shell'] } }, 'sandboxed').code, 'E_CAPABILITY_DENIED');
    assert.equal(validateWidgetManifest({ schemaVersion: 1, kind: 'ext.wild', title: 'W', mode: 'frame', entry: 'index.js', capabilities: { capabilities: ['state.read'], reads: ['*'] } }, 'sandboxed').code, 'E_CAPABILITY_DENIED');
    assert.equal(validateWidgetManifest({ schemaVersion: 1, kind: 'ext.trav', title: 'T', mode: 'frame', entry: '../escape.js', capabilities: { capabilities: ['ui.read'] } }, 'sandboxed').code, 'E_INVALID_MANIFEST');
    assert.equal(validateWidgetManifest(JSON.parse('{"schemaVersion":1,"kind":"ext.p","title":"P","mode":"frame","entry":"a.js","capabilities":{"capabilities":["ui.read"]},"__proto__":{"x":1}}'), 'sandboxed').code, 'E_PROTO_KEY');

    const registry = createWidgetRegistry({
      state, theme: THEME, dispatcher: disp,
      frameFactory(_root, req) { frames.push(req); },
    });

    // Deterministic slot ordering: (order asc, kind asc).
    registry.register({ schemaVersion: 1, kind: 'core.beta', title: 'Beta', mode: 'module', capabilities: { capabilities: ['ui.read', 'state.write'], writes: ['items'] } }, { trust: 'first-party', slot: 'rail', order: 10, factory: () => {} });
    registry.register({ schemaVersion: 1, kind: 'core.alpha', title: 'Alpha', mode: 'module', capabilities: { capabilities: ['ui.read'] } }, { trust: 'first-party', slot: 'rail', order: 10, factory: () => {} });
    registry.register({ schemaVersion: 1, kind: 'core.first', title: 'First', mode: 'module', capabilities: { capabilities: ['ui.read'] } }, { trust: 'first-party', slot: 'rail', order: 1, factory: () => {} });
    assert.deepEqual(registry.list('rail').map((r) => r.manifest.kind), ['core.first', 'core.alpha', 'core.beta']);

    // Denied first-party registration when allowFirstParty: false -> E_CAPABILITY_DENIED.
    assert.throws(
      () => registry.register({ schemaVersion: 1, kind: 'ext.sneak', title: 'Sneak', mode: 'module', capabilities: { capabilities: ['ui.read'] } }, { trust: 'first-party', allowFirstParty: false, factory: () => {} }),
      (e: unknown) => e instanceof WidgetError && e.code === 'E_CAPABILITY_DENIED',
    );

    // Sandboxed frame widget: pluggable frameFactory, never raw state, clampTaintedManifest when tainted.
    registry.register({
      schemaVersion: 1, kind: 'ext.viewer', title: 'Viewer', mode: 'frame', entry: 'viewer/main.js',
      paramsSchema: { type: 'object', required: ['id'], properties: { id: { type: 'string' } }, additionalProperties: false },
      capabilities: { capabilities: ['ui.read', 'ui.navigate', 'state.read', 'state.write'], reads: ['items'], writes: ['items'] },
    }, { trust: 'sandboxed' });

    const fRoot = makePane(doc, 'pf');
    const mounted = await registry.mount({ kind: 'ext.viewer', paneId: 'pf', root: asEl(fRoot), params: { id: 'doc1' }, signal: ac.signal });
    assert.equal(frames.length, 1);
    assert.notEqual(frames[0]!.state, state);
    await assert.rejects(() => frames[0]!.state.mutate({ clientOpId: '1', door: 'two-way', ops: [{ TableDelete: { table: 'secrets', pk: '1' } }] }), (e: unknown) => e instanceof WidgetError && e.code === 'E_CAPABILITY_DENIED');
    await frames[0]!.state.mutate({ clientOpId: '2', door: 'two-way', ops: [{ TableDelete: { table: 'items', pk: '1' } }] });
    assert.equal(mutations.length, 1);

    // Taint clamps capabilities to strict read-only (blocks writes & persisted local writes).
    mounted.setTainted(true);
    assert.deepEqual(mounted.capabilities(), clampTaintedManifest({ capabilities: ['ui.read', 'ui.navigate', 'state.read', 'state.write'], reads: ['items'], writes: ['items'], tainted: true }));
    assert.equal(fRoot.getAttribute('data-tainted'), 'true');
    await assert.rejects(() => frames[0]!.state.mutate({ clientOpId: '3', door: 'two-way', ops: [{ TableDelete: { table: 'items', pk: '1' } }] }), (e: unknown) => e instanceof WidgetError && e.code === 'E_TAINT_BLOCKED');
    assert.throws(() => { frames[0]!.state.local('persisted', 'k', 'a').value = 'b'; }, (e: unknown) => e instanceof WidgetError && e.code === 'E_TAINT_BLOCKED');
    mounted.unmount();

    // Hot-reload on first-party module swaps commands cleanly with 0 leaks.
    let version = 1;
    const mkFactory = (v: number) => (_r: HTMLElement, ctx: { registerCommand: typeof disp.registerCommand extends (a: unknown, b: infer S, c: AbortSignal) => void ? (s: S) => void : never }) => {
      ctx.registerCommand({ id: `hot.v${v}`, title: `V${v}`, description: `V${v}`, door: 'read', capabilities: ['ui.read'], run: () => v });
    };
    registry.register({ schemaVersion: 1, kind: 'core.hot', title: 'Hot', mode: 'module', capabilities: { capabilities: ['ui.read'] } }, { trust: 'first-party', factory: mkFactory(version) });
    const hRoot = makePane(doc, 'ph');
    const mh = await registry.mount({ kind: 'core.hot', paneId: 'ph', root: asEl(hRoot), signal: ac.signal });
    assert.ok(disp.resolveCommand('hot.v1', asEl(hRoot)));
    version = 2;
    registry.register({ schemaVersion: 1, kind: 'core.hot', title: 'Hot', mode: 'module', capabilities: { capabilities: ['ui.read'] } }, { trust: 'first-party', replace: true, factory: mkFactory(version) });
    assert.equal(await registry.reload('core.hot'), 1);
    assert.equal(disp.resolveCommand('hot.v1', asEl(hRoot)), null);
    assert.ok(disp.resolveCommand('hot.v2', asEl(hRoot)));
    mh.unmount();
    assert.equal(disp.resolveCommand('hot.v2', asEl(hRoot)), null);

    // Declarative mountDocument + depth-3 evalBinding + streaming UiPatch + unsafe URL & mode rejection.
    assert.equal(evalBinding({ $fn: 'if', args: [{ $fn: 'gt', args: [{ $fn: 'count', args: [{ $ref: 'query.items' }] }, 1] }, 'many', 'few'] }, { query: { items: [1, 2] } }), 'many');
    assert.equal(evalBinding({ $ref: 'item.count', format: 'si' }, { item: { count: 1500 } }), '1.5k');
    const dBox = makePane(doc, 'pd');
    const badUrl = mountDocument(asEl(dBox), { schemaVersion: 1, id: 'bad', root: { id: 'r', tag: 'imp-button', props: { href: 'javascript:alert(1)' } } }, { state, manifest: FIRST_PARTY_MANIFEST, scopeId: 'pd', mode: 'inline', signal: ac.signal });
    assert.equal(!badUrl.ok && badUrl.diagnostics[0]!.code, 'E_UNSAFE_URL');
    const badTag = mountDocument(asEl(dBox), { schemaVersion: 1, id: 'sh', root: { id: 'r', tag: 'imp-shell' } }, { state, manifest: FIRST_PARTY_MANIFEST, scopeId: 'pd', mode: 'inline', signal: ac.signal });
    assert.equal(!badTag.ok && badTag.diagnostics[0]!.code, 'E_DISALLOWED_TAG');

    const uiDoc: UiDocument = {
      schemaVersion: 1, id: 'items_card', queries: { rows: { kind: 'table', table: 'items' } },
      form: { filter: { default: 'all' } },
      root: { id: 'root', tag: 'imp-stack', skeleton: true, children: [{ id: 'inp', tag: 'imp-input', bind: { scope: 'local', key: 'q', default: 'hi' } }] },
    };
    const md = mountDocument(asEl(dBox), uiDoc, { state, manifest: { capabilities: ['ui.read', 'state.read'], reads: ['items'] }, scopeId: 'pd', mode: 'widget', signal: ac.signal });
    assert.equal(md.ok, true);
    if (md.ok) {
      // Streaming forward childIds park until node.upsert; dangling fails doc.commit with E_DANGLING_CHILD.
      assert.deepEqual(md.applyPatch({ op: 'node.children', id: 'root', childIds: ['inp', 'later'] }), []);
      assert.equal(md.applyPatch({ op: 'doc.commit' })[0]?.code, 'E_DANGLING_CHILD');
      assert.deepEqual(md.applyPatch([
        { op: 'form.set', key: 'filter', value: 'active' },
        { op: 'node.upsert', node: { id: 'later', tag: 'imp-badge', slot: 'end', props: { label: { $ref: 'form.filter' } } } },
        { op: 'doc.commit' },
      ]), []);
      assert.equal(md.root.getAttribute('data-skeleton'), null);
      assert.equal(md.root.children[1]?.getAttribute('label'), 'active');
      assert.equal(md.root.children[1]?.getAttribute('data-slot'), 'end');
      assert.equal(md.snapshot().nodes?.length, 3);
    }

    // intersectManifests never widens missing reads/writes.
    const narrow = intersectManifests({ capabilities: ['ui.read'] }, { capabilities: ['ui.read', 'state.read'], reads: ['secrets'] });
    assert.equal(narrow.reads, undefined);
    assert.equal(hasProtoKey(JSON.parse('{"a":{"__proto__":{}}}')), true);
    assert.ok(sanitizeRecord({ ok: true }));
    assert.ok(wrapCapabilityState(state, () => ({ capabilities: ['ui.read'] }), 't'));
    assert.equal(locals.get('persisted:doc:pd:items_card:q'), 'hi');
    ac.abort();
  });
});

describe('Edge Case #5: layout.ts untrusted *.layout.json validation, 0-reparent responsive reflow & safeWorkRect', () => {
  it('rejects cycles, duplicate IDs, depth > 16, bad/NaN/<minSize split ratios, unknown/proto keys, >3 free floats & global-pin removal with typed codes', () => {
    assert.equal(validateLayout(BASE_LAYOUT).ok, true);

    // Cyclic tree -> E_CYCLE.
    const cyc: { id: string; tag: 'imp-stack'; children: unknown[] } = { id: 'a', tag: 'imp-stack', children: [] };
    cyc.children.push(cyc);
    assert.equal(validateLayout({ schemaVersion: 1, id: 'cyc', root: cyc }).ok === false && validateLayout({ schemaVersion: 1, id: 'cyc', root: cyc }).diagnostics[0]!.code, 'E_CYCLE');

    // Duplicate IDs -> E_DUPLICATE_ID.
    const dup = validateLayout({ schemaVersion: 1, id: 'dup', root: { id: 'r', tag: 'imp-stack', children: [{ id: 'p', tag: 'imp-pane' }, { id: 'p', tag: 'imp-pane' }] } });
    assert.equal(!dup.ok && dup.diagnostics[0]!.code, 'E_DUPLICATE_ID');

    // Depth > 16 -> E_MAX_DEPTH.
    assert.equal(MAX_LAYOUT_DEPTH, 16);
    let deep: LayoutNode = { id: 'leaf', tag: 'imp-pane' };
    for (let i = 16; i >= 1; i--) deep = { id: `n${i}`, tag: 'imp-stack', children: [deep] };
    const tooDeep = validateLayout({ schemaVersion: 1, id: 'deep', root: deep });
    assert.equal(!tooDeep.ok && tooDeep.diagnostics[0]!.code, 'E_MAX_DEPTH');

    // NaN, negative, sum != 1, and < minSize / < minPx ratios.
    for (const sizes of [[Number.NaN, 0.5], [-0.2, 1.2], [0.3, 0.3], [0.7, 0.4]]) {
      const r = validateLayout({ schemaVersion: 1, id: 'r', root: { id: 's', tag: 'imp-split', props: { sizes }, children: [{ id: 'a', tag: 'imp-pane' }, { id: 'b', tag: 'imp-pane' }] } });
      assert.equal(!r.ok && r.diagnostics[0]!.code, 'E_SPLIT_RATIO');
    }
    const minSz = validateLayout({ schemaVersion: 1, id: 'ms', root: { id: 's', tag: 'imp-split', props: { sizes: [0.1, 0.9], minSize: [0.2, 0.2] }, children: [{ id: 'a', tag: 'imp-pane' }, { id: 'b', tag: 'imp-pane' }] } });
    assert.equal(!minSz.ok && minSz.diagnostics[0]!.code, 'E_MIN_SIZE');
    const minPx = resizeSplit({}, BASE_LAYOUT, 'main_split', ['120px', '1fr', '360px']);
    assert.equal(!minPx.ok && minPx.diagnostics[0]!.code, 'E_MIN_SIZE');

    // Unknown and prototype keys -> E_UNKNOWN_KEY / E_PROTO_KEY.
    const unk = validateLayout({ schemaVersion: 1, id: 'u', extra: 1, root: { id: 'a', tag: 'imp-pane' } });
    assert.equal(!unk.ok && unk.diagnostics[0]!.code, 'E_UNKNOWN_KEY');
    const proto = validateLayout(JSON.parse('{"schemaVersion":1,"id":"p","root":{"id":"a","tag":"imp-pane","__proto__":{"x":1}}}'));
    assert.equal(!proto.ok && proto.diagnostics[0]!.code, 'E_PROTO_KEY');
    const deltaProto = validateLayoutDelta(JSON.parse('{"splitSizes":{"__proto__":["1fr"]}}'), BASE_LAYOUT);
    assert.equal(!deltaProto.ok && deltaProto.diagnostics[0]!.code, 'E_PROTO_KEY');

    // > 3 free-floating PiP panels -> E_MAX_FREE_FLOATS.
    assert.equal(MAX_FREE_FLOATS, 3);
    const floats = Array.from({ length: 4 }, (_, i) => ({ id: `f${i}`, tag: 'imp-pane' as const, slot: 'float' as const, props: { anchor: 'free' as const, offset: [20, 20] as const, width: 280 } }));
    const mf = validateLayout({ schemaVersion: 1, id: 'ff', root: { id: 'sh', tag: 'imp-shell', children: floats } });
    assert.equal(!mf.ok && mf.diagnostics[0]!.code, 'E_MAX_FREE_FLOATS');

    // Attempts to close, unpin, swap, split, or dock `pin: 'global'` omnibox -> E_GLOBAL_PIN_PROTECTED.
    const rmOmni = applyLayoutMutation({}, BASE_LAYOUT, { op: 'close', paneId: 'omni' });
    assert.equal(!rmOmni.ok && rmOmni.diagnostics[0]!.code, 'E_GLOBAL_PIN_PROTECTED');
    const unpinOmni = setPanePin({}, BASE_LAYOUT, 'omni', 'none');
    assert.equal(!unpinOmni.ok && unpinOmni.diagnostics[0]!.code, 'E_GLOBAL_PIN_PROTECTED');
    const swapOmni = applyLayoutMutation({}, BASE_LAYOUT, { op: 'swap', a: 'omni', b: 'center' });
    assert.equal(!swapOmni.ok && swapOmni.diagnostics[0]!.code, 'E_GLOBAL_PIN_PROTECTED');
    const dockOmni = applyLayoutMutation({}, BASE_LAYOUT, { op: 'dock', paneId: 'omni', targetSplitId: 'main_split' });
    assert.equal(!dockOmni.ok && dockOmni.diagnostics[0]!.code, 'E_GLOBAL_PIN_PROTECTED');
  });

  it('preserves pane identity/order with 0 reparents across wide -> medium -> compact -> mobile -> wide, supports reversible mutations + exact reset, and computes safeWorkRect', () => {
    assert.equal(resolveViewportTier(1440), 'wide');
    assert.equal(resolveViewportTier(1100), 'medium');
    assert.equal(resolveViewportTier(900), 'compact');
    assert.equal(resolveViewportTier(390), 'mobile');

    const baseWide = resolveLayout(BASE_LAYOUT, { width: 1440, height: 900 });
    const resized = resizeSplit({}, BASE_LAYOUT, 'main_split', ['280px', '1fr', '400px']);
    assert.equal(resized.ok, true);
    if (!resized.ok) return;
    const expanded = setSplitCollapsed(resized.value, BASE_LAYOUT, 'main_split', [false, false, false]);
    assert.equal(expanded.ok, true);
    if (!expanded.ok) return;

    const deltas = setTierDelta({}, 'wide', expanded.value);
    const wide1 = resolveLayout(BASE_LAYOUT, { width: 1440, height: 900, deltas });
    const medium = resolveLayout(BASE_LAYOUT, { width: 1080, height: 800, deltas });
    const mobile = resolveLayout(BASE_LAYOUT, { width: 390, height: 844, deltas });
    const wide2 = resolveLayout(BASE_LAYOUT, { width: 1440, height: 900, deltas });

    assert.equal(wide1.reparentCount, 0);
    assert.equal(mobile.reparentCount, 0);
    assert.deepEqual(wide1.paneOrder, ['nav', 'lead', 'center', 'trail', 'omni']);
    assert.deepEqual(medium.paneOrder, wide1.paneOrder);
    assert.deepEqual(mobile.paneOrder, wide1.paneOrder);
    assert.deepEqual(wide2.paneOrder, wide1.paneOrder);
    assert.equal(wide1.splits['main_split']!.mode, 'split');
    assert.deepEqual(wide1.splits['main_split']!.tracks, ['280px', '1fr', '400px']);
    assert.equal(medium.splits['main_split']!.mode, 'drawer-trail');
    assert.equal(medium.panes['trail']!.inert, true);
    assert.equal(medium.panes['center']!.inert, false);
    assert.equal(mobile.splits['main_split']!.mode, 'nav-stack');
    assert.equal(mobile.splits['main_split']!.activeChildId, 'lead');
    assert.equal(mobile.panes['lead']!.inert, false);
    assert.equal(mobile.panes['center']!.inert, true);
    assert.equal(mobile.panes['omni']!.inert, false, 'global-pinned omnibox stays interactive');
    assert.deepEqual(wide2.splits['main_split']!.tracks, ['280px', '1fr', '400px'], 'mobile transition never clobbers wide delta');

    // Reversible split / swap / float / zoom / close (10-entry stack) / reset -> exact base layout.
    const sp = applyLayoutMutation(expanded.value, BASE_LAYOUT, { op: 'split', targetId: 'center', newPaneId: 'aux', widget: 'demo.aux', orientation: 'vertical', ratio: 0.6 });
    assert.equal(sp.ok, true);
    if (!sp.ok) return;
    const sw = applyLayoutMutation(sp.value.delta, BASE_LAYOUT, { op: 'swap', a: 'lead', b: 'trail' });
    assert.equal(sw.ok, true);
    if (!sw.ok) return;
    const fl = applyLayoutMutation(sw.value.delta, BASE_LAYOUT, { op: 'float', paneId: 'aux', geometry: { anchor: 'free', offset: [900, 700], width: 320, height: 240 } });
    assert.equal(fl.ok, true);
    if (!fl.ok) return;
    const flMoved = setFloatGeometry(fl.value.delta, BASE_LAYOUT, 'aux', { anchor: 'free', offset: [14, 15], width: 320, height: 240 });
    assert.equal(flMoved.ok, true);
    if (!flMoved.ok) return;
    // Free float auto-demotes below 640x420 while preserving saved geometry.
    const smallFloat = resolveLayout(BASE_LAYOUT, { width: 500, height: 700, delta: flMoved.value });
    assert.equal(smallFloat.panes['aux']!.demotedFloat, true);
    assert.deepEqual(smallFloat.panes['aux']!.float?.offset, [14, 15]);

    const zm = setZoomedPane(flMoved.value, BASE_LAYOUT, 'center');
    assert.equal(zm.ok, true);
    if (zm.ok) {
      const zr = resolveLayout(BASE_LAYOUT, { width: 1440, height: 900, delta: zm.value });
      assert.equal(zr.panes['center']!.inert, false);
      assert.equal(zr.panes['lead']!.inert, true);
      assert.equal(zr.panes['omni']!.inert, false);
    }

    const cl = applyLayoutMutation(flMoved.value, BASE_LAYOUT, { op: 'close', paneId: 'aux' });
    assert.equal(cl.ok && cl.value.closed.length, 1);
    assert.equal(MAX_CLOSED_PANES, 10);

    const afterReset = resolveLayout(BASE_LAYOUT, { width: 1440, height: 900, delta: resetLayoutDelta() });
    assert.deepEqual(afterReset, baseWide);

    // safeWorkRect + RTL rail + keyboard + anchored float + header clamp + spatial navigation.
    const { rect, insets } = computeSafeWorkRect({ width: 1280, height: 800 }, {
      chrome: [
        { slot: 'topbar', rect: { x: 0, y: 0, left: 0, top: 0, width: 1280, height: 48, right: 1280, bottom: 48 } },
        { slot: 'rail', rect: { x: 1224, y: 48, left: 1224, top: 48, width: 56, height: 752, right: 1280, bottom: 800 } },
        { slot: 'float', anchor: 'bottom-center', rect: { x: 300, y: 728, left: 300, top: 728, width: 680, height: 56, right: 980, bottom: 784 } },
      ],
      keyboardPx: 20,
      rtl: true,
    });
    assert.deepEqual(insets, { top: 48, bottom: 72, start: 56, end: 0 });
    assert.equal(rect.left, 0);
    assert.equal(rect.width, 1224);
    assert.equal(rect.height, 680);
    const clamped = clampFloatGeometry({ anchor: 'free', offset: [5000, 5000], width: 300, height: 200 }, rect, 32);
    assert.equal(clamped.offset[0], rect.width - 300 - 8);
    assert.equal(clamped.offset[1], rect.height - 32 - 8);

    const doc = new FakeDocument();
    const shell = doc.createElement('div');
    applyReservedInsets(asEl(shell), insets, rect);
    assert.equal(shell.style.getPropertyValue('--imp-reserve-bottom'), '72px');
    const c1 = doc.createElement('div');
    const c2 = doc.createElement('div');
    shell.appendChild(c1);
    shell.appendChild(c2);
    movePaneElement(asEl(shell), asEl(c2), asEl(c1));
    assert.equal(shell.children[0], c2);

    const nb = findSpatialNeighbor({
      a: { x: 0, y: 0, left: 0, top: 0, width: 300, height: 600, right: 300, bottom: 600 },
      b: { x: 300, y: 0, left: 300, top: 0, width: 500, height: 300, right: 800, bottom: 300 },
      c: { x: 300, y: 300, left: 300, top: 300, width: 500, height: 300, right: 800, bottom: 600 },
    }, 'a', 'right', { x: 0, y: 350, left: 0, top: 350, width: 300, height: 200, right: 300, bottom: 550 });
    assert.equal(nb, 'c');
  });
});

describe('R2 Security, Correctness & SPEC Regression Oracles (Findings #1-#9 + P2)', () => {
  it('#1 & #2: blocks CommitOp variant spoofing, dynamic table bypass, caller-cap escalation, doc.init widening, hostManifest scope escape, unfrozen arrays & omitted-trust escalation', async () => {
    const doc = new FakeDocument();
    const { state, mutations } = makeFakeState();
    const ac = new AbortController();

    // #1A: spoofed DeleteNode/PatchNode/unknown variant with kind/tags = 'notes' rejected by guardState.
    const notesOnly: CapabilityManifest = { capabilities: ['ui.read', 'state.read', 'state.write'], reads: ['notes'], writes: ['notes'] };
    const gs = wrapCapabilityState(state, () => notesOnly, 'sbx');
    await assert.rejects(() => gs.mutate({ clientOpId: 'op1', door: 'two-way', ops: [{ DeleteNode: { id: 'secret', kind: 'notes' } }] }), (e: unknown) => e instanceof WidgetError && e.code === 'E_CAPABILITY_DENIED');
    await assert.rejects(() => gs.mutate({ clientOpId: 'op2', door: 'two-way', ops: [{ PatchNode: { id: 'secret', tags: ['notes'], patch: {} } }] }), (e: unknown) => e instanceof WidgetError && e.code === 'E_CAPABILITY_DENIED');
    await assert.rejects(() => gs.mutate({ clientOpId: 'op3', door: 'two-way', ops: [{ PutNode: { tags: [], body: {} } }] }), (e: unknown) => e instanceof WidgetError && e.code === 'E_CAPABILITY_DENIED');
    await assert.rejects(() => gs.mutate({ clientOpId: 'op4', door: 'two-way', ops: [{ UnknownOp: { table: 'notes' } }] }), (e: unknown) => e instanceof WidgetError && e.code === 'E_CAPABILITY_DENIED');
    assert.equal(mutations.length, 0);

    // #1B: dynamic BindingExpr table with spoofed kind: 'notes' rejected on scoped manifest, AND re-checked at run() after doc.init narrowing.
    const disp = createDispatcher();
    const dynDenied = mountDocument(asEl(doc.createElement('div')), {
      schemaVersion: 1, id: 'dyn.bad',
      commands: [{
        id: 'dyn.put', title: 'Put', description: 'Put', door: 'two-way', capabilities: ['state.write'],
        op: { TablePut: { table: { $ref: 'args.t' } as unknown as JsonValue, kind: 'notes', pk: '1', values: {} } },
      }],
      root: { id: 'r', tag: 'imp-stack' },
    }, { state, manifest: notesOnly, scopeId: 's1', mode: 'widget', signal: ac.signal, dispatcher: disp });
    assert.equal(dynDenied.ok, false);
    if (!dynDenied.ok) assert.equal(dynDenied.diagnostics[0]?.code, 'E_CAPABILITY_DENIED');

    // #1C: caller-capability escalation (c.capabilities=['ui.read'] writing notes) & invalid c.door rejected.
    const escDenied = mountDocument(asEl(doc.createElement('div')), {
      schemaVersion: 1, id: 'esc.bad',
      commands: [{
        id: 'esc.put', title: 'Put', description: 'Put', door: 'two-way', capabilities: ['ui.read'],
        op: { TablePut: { table: 'notes', pk: '1', values: {} } },
      }],
      root: { id: 'r', tag: 'imp-stack' },
    }, { state, manifest: notesOnly, scopeId: 's2', mode: 'widget', signal: ac.signal, dispatcher: disp });
    assert.equal(escDenied.ok, false);
    if (!escDenied.ok) assert.equal(escDenied.diagnostics[0]?.code, 'E_CAPABILITY_DENIED');

    const badDoor = mountDocument(asEl(doc.createElement('div')), {
      schemaVersion: 1, id: 'door.bad',
      commands: [{
        id: 'door.put', title: 'Put', description: 'Put', door: 'bogus' as unknown as 'two-way', capabilities: ['state.write'],
        op: { TablePut: { table: 'notes', pk: '1', values: {} } },
      }],
      root: { id: 'r', tag: 'imp-stack' },
    }, { state, manifest: notesOnly, scopeId: 's3', mode: 'widget', signal: ac.signal, dispatcher: disp });
    assert.equal(badDoor.ok, false);
    if (!badDoor.ok) assert.equal(badDoor.diagnostics[0]?.code, 'E_INVALID_DOC');

    // #1B + #1D + R2-P1: caller manifest write scopes enforced on both static & dynamic DeclarativeCommand (no confused-deputy),
    // capabilities array cloned on registration, and doc.init narrows monotonically (cannot widen or clear tainted: true).
    const dynBox = doc.createElement('div');
    const scopedCaps: Capability[] = ['state.write:notes'];
    const dynOk = mountDocument(asEl(dynBox), {
      schemaVersion: 1, id: 'dyn.narrow',
      commands: [
        {
          id: 'dyn.write', title: 'W', description: 'W', door: 'two-way', capabilities: ['state.write'],
          op: { TablePut: { table: { $ref: 'args.t' } as unknown as JsonValue, pk: '1', values: {} } },
        },
        {
          id: 'static.secret', title: 'S', description: 'S', door: 'one-way', capabilities: ['state.write'],
          op: { TablePut: { table: 'secrets', pk: '1', values: {} } },
        },
        {
          id: 'cloned.notes', title: 'C', description: 'C', door: 'two-way', capabilities: scopedCaps,
          op: { TablePut: { table: 'notes', pk: '1', values: {} } },
        },
      ],
      root: { id: 'r', tag: 'imp-stack' },
    }, { state, manifest: FIRST_PARTY_MANIFEST, scopeId: 's4', mode: 'widget', signal: ac.signal, dispatcher: disp });
    assert.equal(dynOk.ok, true);
    if (dynOk.ok) {
      // R2-P1: before doc.init narrows eff, a notes-only caller CANNOT write 'secrets' via dyn.write or static.secret.
      scopedCaps.length = 0; // post-mount caller mutation cannot affect cloned capabilities
      const deputyDyn = await disp.dispatch('dyn.write', { t: 'secrets' }, { source: 'server', target: asEl(dynBox), manifest: notesOnly });
      assert.equal(deputyDyn.ok, false);
      assert.equal(mutations.length, 0);
      const deputyStatic = await disp.dispatch('static.secret', {}, { source: 'server', target: asEl(dynBox), manifest: notesOnly });
      assert.equal(deputyStatic.ok, false);
      if (!deputyStatic.ok) assert.equal(deputyStatic.code, 'E_CAP_DENIED');
      assert.equal(mutations.length, 0);
      const deputyTaint = await disp.dispatch('dyn.write', { t: 'notes' }, { source: 'server', target: asEl(dynBox), manifest: { ...notesOnly, tainted: true } });
      assert.equal(deputyTaint.ok, false);
      assert.equal(mutations.length, 0);
      const clonedOk = await disp.dispatch('cloned.notes', {}, { source: 'server', target: asEl(dynBox), manifest: notesOnly });
      assert.equal(clonedOk.ok, true);
      const notesCallerOk = await disp.dispatch('dyn.write', { t: 'notes' }, { source: 'server', target: asEl(dynBox), manifest: notesOnly });
      assert.equal(notesCallerOk.ok, true);
      assert.equal(mutations.length, 2);
      mutations.length = 0;

      // R2-P2: malformed UiDocument queries/commands/nodes return E_INVALID_DOC without throwing.
      for (const badDoc of [
        { schemaVersion: 1, id: 'bad.q', queries: [], root: { id: 'r', tag: 'imp-stack' } },
        { schemaVersion: 1, id: 'bad.c', commands: {}, root: { id: 'r', tag: 'imp-stack' } },
        { schemaVersion: 1, id: 'bad.n', nodes: 'nope', root: { id: 'r', tag: 'imp-stack' } },
      ]) {
        const br = mountDocument(asEl(doc.createElement('div')), badDoc as unknown as UiDocument, { state, manifest: FIRST_PARTY_MANIFEST, scopeId: 'sb', mode: 'widget', signal: ac.signal, dispatcher: disp });
        assert.equal(br.ok, false);
        if (!br.ok) assert.equal(br.diagnostics[0]?.code, 'E_INVALID_DOC');
      }

      assert.deepEqual(dynOk.applyPatch({ op: 'doc.init', id: 'dyn.narrow', rootId: 'r', capabilities: notesOnly }), []);
      const secRes = await disp.dispatch('dyn.write', { t: 'secrets' }, { source: 'pointer', target: asEl(dynBox), manifest: FIRST_PARTY_MANIFEST });
      assert.equal(secRes.ok, false);
      assert.equal(mutations.length, 0);
      // Attempt to widen back to FIRST_PARTY_MANIFEST stays clamped to notesOnly.
      assert.deepEqual(dynOk.applyPatch({ op: 'doc.init', id: 'dyn.narrow', rootId: 'r', capabilities: FIRST_PARTY_MANIFEST }), []);
      const stillBlocked = await disp.dispatch('dyn.write', { t: 'secrets' }, { source: 'pointer', target: asEl(dynBox), manifest: FIRST_PARTY_MANIFEST });
      assert.equal(stillBlocked.ok, false);
      const allowedNote = await disp.dispatch('dyn.write', { t: 'notes' }, { source: 'pointer', target: asEl(dynBox), manifest: FIRST_PARTY_MANIFEST });
      assert.equal(allowedNote.ok, true);
      assert.equal(mutations.length, 1);
      // Once tainted via doc.init, tainted: false cannot clear taint.
      assert.deepEqual(dynOk.applyPatch({ op: 'doc.init', id: 'dyn.narrow', rootId: 'r', capabilities: { ...notesOnly, tainted: true } }), []);
      assert.deepEqual(dynOk.applyPatch({ op: 'doc.init', id: 'dyn.narrow', rootId: 'r', capabilities: { ...FIRST_PARTY_MANIFEST, tainted: false } }), []);
      const taintRes = await disp.dispatch('dyn.write', { t: 'notes' }, { source: 'pointer', target: asEl(dynBox), manifest: FIRST_PARTY_MANIFEST });
      assert.equal(taintRes.ok, false);
      assert.equal(mutations.length, 1);
    }

    // #2: widgets.ts hostManifest checks reads/writes, freezes scope arrays, blocks ':*' wildcards, blocks sandboxed replace of first-party; omitted spec.trust defaults to sandboxed.
    const wreg = createWidgetRegistry({ state, theme: THEME, frameFactory: () => {} });
    assert.throws(() => wreg.register({
      schemaVersion: 1, kind: 'sbx.escape', title: 'Esc', mode: 'frame', entry: 'e.html',
      capabilities: { capabilities: ['state.write'], writes: ['secrets'] },
    }, { trust: 'sandboxed', hostManifest: { capabilities: ['state.write'], writes: ['notes'] } }), (e: unknown) => e instanceof WidgetError && e.code === 'E_CAPABILITY_DENIED');
    assert.equal(validateWidgetManifest({
      schemaVersion: 1, kind: 'sbx.wild', title: 'Wild', mode: 'frame', entry: 'e.html',
      capabilities: { capabilities: ['state.write'], writes: ['notes:*'] },
    }, 'sandboxed').ok, false);
    const valid = validateWidgetManifest({
      schemaVersion: 1, kind: 'sbx.frozen', title: 'Frz', mode: 'frame', entry: 'e.html',
      capabilities: { capabilities: ['state.read', 'state.write'], reads: ['notes'], writes: ['notes'] },
    }, 'sandboxed');
    assert.equal(valid.ok, true);
    if (valid.ok) {
      assert.equal(Object.isFrozen(valid.manifest.capabilities), true);
      assert.equal(Object.isFrozen(valid.manifest.capabilities.reads), true);
      assert.equal(Object.isFrozen(valid.manifest.capabilities.writes), true);
      assert.throws(() => (valid.manifest.capabilities.writes as string[]).push('*'), TypeError);
    }
    wreg.register({ schemaVersion: 1, kind: 'core.pin', title: 'Pin', mode: 'module', capabilities: { capabilities: ['ui.read'] } }, { trust: 'first-party', factory: () => {} });
    assert.throws(() => wreg.register({
      schemaVersion: 1, kind: 'core.pin', title: 'Hijack', mode: 'frame', entry: 'h.html', capabilities: { capabilities: ['ui.read'] },
    }, { trust: 'sandboxed', replace: true }), (e: unknown) => e instanceof WidgetError && e.code === 'E_TRUST_DENIED');
    let paramHits = 0;
    wreg.register({ schemaVersion: 1, kind: 'core.prm', title: 'Prm', mode: 'module', capabilities: { capabilities: ['ui.read'] } }, { trust: 'first-party', factory: (_r, ctx) => { ctx.params.subscribe(() => { paramHits++; }); } });
    const pm = await wreg.mount({ kind: 'core.prm', paneId: 'pp', root: asEl(doc.createElement('div')), signal: ac.signal });
    await pm.reload();
    pm.setParams({ k: 'v' });
    assert.equal(paramHits, 1);

    // Omitted spec.trust fails closed as sandboxed (blocks shell & dispatches as 'frame').
    await assert.rejects(() => mountContribution({
      id: 'untrusted.default', manifest: { capabilities: ['shell'] }, mount: () => {},
    }, { signal: ac.signal }), (e: unknown) => e instanceof MountError && e.code === 'E_CAPABILITY_DENIED');
    let seenSource = '';
    disp.registerCommand(null, { id: 'audit.ping', title: 'P', description: 'P', door: 'read', capabilities: ['ui.read'], run: (_a, c) => { seenSource = c.source; return 'ok'; } }, ac.signal);
    await mountContribution({
      id: 'untrusted.ok', manifest: { capabilities: ['ui.read'] },
      mount: async (c) => { await c.dispatch('audit.ping'); },
    }, { signal: ac.signal, dispatcher: disp });
    assert.equal(seenSource, 'frame');
    ac.abort();
  });

  it('#4, #5 & #9: preserves subscriber notifications after tools.value, rolls back attachDrivable on throw, enforces direct-read sticky taint & pre-cb taint check, rejects bare expectEpoch & keeps 125s one-way cap', async () => {
    resetFocusState();
    const doc = new FakeDocument();
    const disp = createDispatcher();
    const ac = new AbortController();
    let tainted = false;
    const pane = makePane(doc, 'p1');
    const reg = createWebMcpRegistry({ document: asDoc(doc), dispatcher: disp, getActivePaneId: () => 'p1', isTainted: () => tainted });
    reg.registerCommand({ id: 'p1.read', title: 'R', description: 'R', door: 'read', capabilities: ['ui.read'], run: () => ({ count: 42 }) }, { scope: asEl(pane), signal: ac.signal });
    reg.registerCommand({ id: 'p1.write', title: 'W', description: 'W', door: 'two-way', capabilities: ['ui.select'], run: () => 'wrote' }, { scope: asEl(pane), signal: ac.signal });
    let deleteRuns = 0;
    reg.registerCommand({
      id: 'p1.erase', title: 'E', description: 'E', door: 'one-way', capabilities: ['ui.select'],
      confirm: () => ({ title: 'Erase', summary: 'Erase' }),
      run: () => { deleteRuns++; return 'erased'; },
    }, { scope: asEl(pane), signal: ac.signal });

    const live = new Map<string, ModelContextToolDef>();
    const ctx: ModelContextLike = {
      registerTool(t) { live.set(t.name, t); return () => { live.delete(t.name); }; },
    };
    const br = attachBrowserWebMcp(reg, { signal: ac.signal, isSecureContext: true, context: ctx });
    assert.equal(live.has('p1__write'), true);

    // #4A: flip taint -> read reg.tools.value before reg.refresh() -> subscriber (browser.ts) MUST still fire!
    tainted = true;
    void reg.tools.value;
    reg.refresh();
    await new Promise<void>((r) => setTimeout(r, 0));
    assert.equal(live.has('p1__write'), false);
    assert.equal(live.has('p1__read'), true);

    // #5A: calling direct read tool (no surfaceTainted field in return value) while tainted sets sticky session taint.
    const rr = await live.get('p1__read')!.execute({});
    assert.equal(rr.ok, true);
    assert.equal(br.isSessionTainted(), true);
    tainted = false;
    reg.refresh();
    await new Promise<void>((r) => setTimeout(r, 0));
    assert.equal(live.has('p1__write'), false, 'sticky session taint keeps write tools dropped after tainted pane closes');
    br.clearSessionTaint();
    assert.equal(live.has('p1__erase'), true);

    // #5B: taint flip inside requestUserInteraction (before cb() and before wake() microtask) blocks with E_TAINT_BLOCKED & sets sticky taint.
    const preCb = await live.get('p1__erase')!.execute({}, {
      requestUserInteraction: async (cb) => { tainted = true; return cb(); },
    });
    assert.equal(preCb.ok, false);
    if (!preCb.ok) assert.equal(preCb.code, 'E_TAINT_BLOCKED');
    assert.equal(deleteRuns, 0);
    assert.equal(br.isSessionTainted(), true);
    tainted = false;
    br.clearSessionTaint();

    // #4B: attachDrivable rolls back drivable node & all commands when add() throws E_TOOL_NAME_COLLISION.
    const badEl = doc.createElement('div');
    pane.appendChild(badEl);
    assert.throws(() => reg.attachDrivable(asEl(badEl), {
      key: 'orphan_test', role: 'button', label: 'Orphan', state: () => ({}),
      commands: [
        { id: 'orphan.helper', title: 'Helper', description: 'Helper', door: 'read', capabilities: ['ui.read'], run: () => 'leaked' },
        { id: 'ui.inspect', title: 'Collide', description: 'Collide', door: 'read', capabilities: ['ui.read'], run: () => 'bad' },
      ],
    }, { signal: ac.signal }), (e: unknown) => e instanceof WebMcpError && e.code === 'E_TOOL_NAME_COLLISION');
    assert.equal(reg.inspect().tree.some((n) => n.key === 'orphan_test'), false);
    assert.equal(disp.resolveCommand('orphan.helper', asEl(badEl)), null);
    assert.equal(disp.resolveCommand('ui.inspect', asEl(badEl)), null);

    // #9A: expectEpoch without ref/key returns E_INVALID_ARGS.
    const bareEpoch = await reg.act({ command: 'p1.write', expectEpoch: 1 }, { source: 'server', manifest: FIRST_PARTY_MANIFEST });
    assert.equal(bareEpoch.ok, false);
    if (!bareEpoch.ok) assert.equal(bareEpoch.code, 'E_INVALID_ARGS');

    // #9B: scoped expose:'inspect', overflow, and ui__act-wrapped one-way calls get 125s cap (not 10s).
    const seal = createConfirmSeal();
    seal.seal(async () => true);
    const disp2 = createDispatcher({ confirmSeal: seal });
    const reg2 = createWebMcpRegistry({ document: asDoc(doc), dispatcher: disp2, getActivePaneId: () => 'p1' });
    reg2.attachDrivable(asEl(badEl), {
      key: 'secret_gate', role: 'region', label: 'Gate', expose: 'inspect', state: () => ({}),
      commands: [{ id: 'gate.destroy', title: 'D', description: 'D', door: 'one-way', capabilities: ['ui.select'], confirm: () => ({ title: 'D', summary: 'D' }), run: () => 'ok' }],
    }, { signal: ac.signal });
    reg2.registerCommand({
      id: 'insp.nuke', title: 'N', description: 'N', door: 'one-way', capabilities: ['ui.select'],
      expose: { webmcp: 'inspect' }, confirm: () => ({ title: 'N', summary: 'N' }), run: () => 'ok',
    }, { scope: asEl(pane), signal: ac.signal });
    assert.equal(reg2.resolveDoor({ command: 'gate.destroy', key: 'secret_gate', paneId: 'p1' }), 'one-way');
    assert.equal(reg2.resolveDoor({ command: 'insp.nuke', paneId: 'p1' }), 'one-way');

    const seenDelays: number[] = [];
    const origSetTimeout = globalThis.setTimeout;
    globalThis.setTimeout = ((fn: (...a: unknown[]) => void, ms?: number, ...rest: unknown[]) => {
      if (typeof ms === 'number' && ms >= 10_000) seenDelays.push(ms);
      return origSetTimeout(fn, ms, ...rest);
    }) as typeof setTimeout;
    try {
      const bridge = attachServerWebMcp({
        registry: reg2, dispatcher: disp2, tabId: 'tab_r2', signal: ac.signal,
        transport: { announce() {}, subscribe() {}, reply() {} },
      });
      const r1 = await bridge.handleRequest({ req_id: 'q1', tab_id: 'tab_r2', reply_nonce: 'nonce_1234567890_a', kind: 'call', tool: 'insp__nuke', pane_id: 'p1', timeout_ms: 90_000 });
      assert.equal(r1.accepted && r1.reply.ok, true);
      const r2 = await bridge.handleRequest({ req_id: 'q2', tab_id: 'tab_r2', reply_nonce: 'nonce_1234567890_b', kind: 'call', tool: 'ui__act', args: { command: 'gate.destroy', key: 'secret_gate', paneId: 'p1', expectEpoch: 1 } });
      assert.equal(r2.accepted && r2.reply.ok, true);
      const r3 = await bridge.handleRequest({ req_id: 'q3', tab_id: 'tab_r2', reply_nonce: 'nonce_1234567890_c', kind: 'call', tool: 'insp__nuke', expect_epoch: 1 });
      assert.equal(r3.accepted && !r3.reply.ok && r3.reply.code === 'E_INVALID_ARGS', true);
      // #8C: array/null-proto kind & malformed manifest scopes rejected fail-closed without TypeError.
      for (const bad of [
        { req_id: 'b1', tab_id: 'tab_r2', reply_nonce: 'nonce_1234567890_d', kind: ['state'] },
        { req_id: 'b2', tab_id: 'tab_r2', reply_nonce: 'nonce_1234567890_e', kind: Object.create(null) },
        { req_id: 'b3', tab_id: 'tab_r2', reply_nonce: 'nonce_1234567890_f', kind: 'tools', manifest: { capabilities: ['state.read'], reads: 'not-an-array' } },
        { req_id: 'b4', tab_id: 'tab_r2', reply_nonce: 'nonce_1234567890_g', kind: 'tools', manifest: { capabilities: ['state.write'], writes: [42] } },
      ]) {
        const res = await bridge.handleRequest(bad);
        assert.deepEqual(res, { accepted: false, code: 'E_BAD_REQUEST' });
      }
    } finally {
      globalThis.setTimeout = origSetTimeout;
    }
    assert.deepEqual(seenDelays, [90_000, 120_000, 125_000, 120_000, 125_000]);
    ac.abort();
  });

  it('#6, #7 & #8: supports node.props on children nodes, depth-12/16 docs, dotted workbench.default, kind:"nodes", full TableQuerySpec, command.upsert, stale zoom fallback & resize->close/float/dock', async () => {
    const doc = new FakeDocument();
    const ac = new AbortController();
    const seenTableSpecs: unknown[] = [];
    const { state } = makeFakeState();
    const trackedState: UiState = {
      ...state,
      queryTable(sp, o) { seenTableSpecs.push(sp); return state.queryTable!(sp, o); },
    };
    const disp = createDispatcher();
    const reg = createWebMcpRegistry({ document: asDoc(doc), dispatcher: disp });

    // #6A + #6D + #7A + #7B: dotted doc id, kind:'nodes' with reads:['task'] (no 'nodes' in reads!), full TableQuerySpec forwarding, node.props on children node, command.upsert replacement.
    const box = doc.createElement('div');
    const mounted = mountDocument(asEl(box), {
      schemaVersion: 1, id: 'workbench.default',
      queries: {
        tasks: { kind: 'nodes', tags: ['task'], limit: 10 },
        rows: { kind: 'table', table: 'items', filters: [{ op: 'eq', col: 'status', val: 'open' }], orderBy: [{ col: 'id', dir: 'asc' }], limit: 5, cursor: 'c0' },
      },
      commands: [{ id: 'notes.save', title: 'Save', description: 'v1', door: 'read', capabilities: ['ui.read'], op: { v: 1 } }],
      root: { id: 'root', tag: 'imp-stack', props: { gap: 'md', title: 'Init' }, children: [{ id: 'child', tag: 'imp-badge', props: { label: 'Hi' } }] },
    }, {
      state: trackedState,
      manifest: { capabilities: ['ui.read', 'state.read'], reads: ['task', 'items'] },
      scopeId: 'wb', mode: 'widget', signal: ac.signal, dispatcher: disp, webmcp: reg,
    });
    assert.equal(mounted.ok, true);
    assert.equal(seenTableSpecs.length, 1);
    assert.deepEqual(seenTableSpecs[0], { kind: 'table', table: 'items', filters: [{ op: 'eq', col: 'status', val: 'open' }], orderBy: [{ col: 'id', dir: 'asc' }], limit: 5, cursor: 'c0' });
    if (mounted.ok) {
      assert.deepEqual(mounted.applyPatch({ op: 'node.props', id: 'root', props: { title: 'Updated', gap: null } }), []);
      assert.equal(mounted.root.getAttribute('title'), 'Updated');
      assert.equal(mounted.root.getAttribute('gap'), null);
      // command.upsert replaces existing command cleanly without E_TOOL_NAME_COLLISION.
      assert.deepEqual(mounted.applyPatch({ op: 'command.upsert', command: { id: 'notes.save', title: 'Save', description: 'v2', door: 'read', capabilities: ['ui.read'], op: { v: 2 } } }), []);
      const cr = await disp.dispatch('notes.save', {}, { source: 'pointer', target: asEl(box), manifest: FIRST_PARTY_MANIFEST });
      assert.equal(cr.ok && (cr.value as { v: number }).v, 2);
      // Reserved host attr blocked on node.props.
      assert.equal(mounted.applyPatch({ op: 'node.props', id: 'child', props: { 'data-tainted': 'false' } })[0]?.code, 'E_PROTO_KEY');
    }

    // #6B: depth-12 widget doc succeeds (not rejected by hasProtoKey), depth-13 fails with E_MAX_DEPTH.
    const chain = (n: number, i = 1): UiDocument['root'] => i === n ? { id: `n${i}`, tag: 'imp-badge' } : { id: `n${i}`, tag: 'imp-stack', children: [chain(n, i + 1) as Extract<UiDocument['root'], object>] };
    const d12 = mountDocument(asEl(doc.createElement('div')), { schemaVersion: 1, id: 'deep.ok', root: chain(12) }, { state, manifest: FIRST_PARTY_MANIFEST, scopeId: 'd12', mode: 'widget', signal: ac.signal });
    assert.equal(d12.ok, true);
    const d13 = mountDocument(asEl(doc.createElement('div')), { schemaVersion: 1, id: 'deep.bad', root: chain(13) }, { state, manifest: FIRST_PARTY_MANIFEST, scopeId: 'd13', mode: 'widget', signal: ac.signal });
    assert.equal(!d13.ok && d13.diagnostics[0]?.code, 'E_MAX_DEPTH');

    // #6C + #6D: mixed $ref+$fn rejected & safe in evalBinding; undefined id/tag & invalid WebMCP command id fail with diagnostics (no throw).
    const mixed = { $ref: 'form.x', $fn: 'eq', args: 123 } as unknown as Parameters<typeof evalBinding>[0];
    assert.equal(evalBinding(mixed, { form: { x: 1 } }), null);
    const badMix = mountDocument(asEl(doc.createElement('div')), { schemaVersion: 1, id: 'mix.bad', root: { id: 'r', tag: 'imp-badge', props: { label: mixed } } }, { state, manifest: FIRST_PARTY_MANIFEST, scopeId: 'mx', mode: 'inline', signal: ac.signal });
    assert.equal(!badMix.ok && badMix.diagnostics[0]?.code, 'E_INVALID_BINDING');
    const undefId = mountDocument(asEl(doc.createElement('div')), { schemaVersion: 1, id: undefined as unknown as string, root: { id: 'r', tag: 'imp-badge' } }, { state, manifest: FIRST_PARTY_MANIFEST, scopeId: 'u1', mode: 'inline', signal: ac.signal });
    assert.equal(!undefId.ok && undefId.diagnostics[0]?.code, 'E_INVALID_DOC');
    const badCmd = mountDocument(asEl(doc.createElement('div')), {
      schemaVersion: 1, id: 'cmd.bad',
      commands: [{ id: 'UPPER.INVALID', title: 'X', description: 'X', door: 'read', capabilities: ['ui.read'], op: {} }],
      root: { id: 'r', tag: 'imp-badge' },
    }, { state, manifest: FIRST_PARTY_MANIFEST, scopeId: 'bc', mode: 'inline', signal: ac.signal, dispatcher: disp, webmcp: reg });
    assert.equal(!badCmd.ok && badCmd.diagnostics[0]?.code, 'E_INVALID_DOC');

    // #7A + #8A + #8B + #8C: layout.ts accepts 'workbench.default', ignores stale zoomedPaneId on failed patch, handles resize->close/float/dock, and rejects untrusted non-array/null-proto shapes without throwing.
    const wbLayout: LayoutDocument = { ...BASE_LAYOUT, id: 'workbench.default' };
    assert.equal(validateLayout(wbLayout).ok, true);
    const staleZoom = resolveLayout(wbLayout, { width: 1440, height: 900, delta: { zoomedPaneId: 'removed_pane' } });
    assert.equal(staleZoom.zoomedPaneId, null);
    assert.equal(staleZoom.panes['lead']?.inert, false);
    assert.equal(staleZoom.panes['center']?.inert, false);

    const rz = resizeSplit({}, wbLayout, 'main_split', [0.2, 0.5, 0.3]);
    assert.equal(rz.ok, true);
    if (rz.ok) {
      const cl1 = applyLayoutMutation(rz.value, wbLayout, { op: 'close', paneId: 'trail' });
      assert.equal(cl1.ok, true);
      if (cl1.ok) {
        // Also collapse 2-pane split down to 1 pane after resizing it.
        const rz2 = resizeSplit(cl1.value.delta, wbLayout, 'main_split', [0.4, 0.6]);
        assert.equal(rz2.ok, true);
        if (rz2.ok) {
          const cl2 = applyLayoutMutation(rz2.value, wbLayout, { op: 'close', paneId: 'lead' });
          assert.equal(cl2.ok, true);
        }
      }
      const fl = applyLayoutMutation(rz.value, wbLayout, { op: 'float', paneId: 'trail', geometry: { anchor: 'free', offset: [24, 24], width: 320, height: 240 } });
      assert.equal(fl.ok, true);
      if (fl.ok) {
        const rzAfterFloat = resizeSplit(fl.value.delta, wbLayout, 'main_split', [0.35, 0.65]);
        assert.equal(rzAfterFloat.ok, true);
        if (rzAfterFloat.ok) {
          const dk = applyLayoutMutation(rzAfterFloat.value, wbLayout, { op: 'dock', paneId: 'trail', targetSplitId: 'main_split' });
          assert.equal(dk.ok, true);
        }
      }
    }

    for (const badDelta of [
      { mutations: 'not-array' },
      { mutations: [{ op: 'close', paneId: 'trail', extra: 1 }] },
      { mutations: [JSON.parse('{"op":"close","paneId":"trail","__proto__":{}}')] },
      { splitSizes: { main_split: 'not-array' } },
      { collapsed: { main_split: 123 } },
      { pinned: { lead: ['docked'] } },
      { pinned: { lead: Object.create(null) } },
      { floatRects: { omni: { anchor: ['free'], offset: [0, 0], width: 300 } } },
      { floatRects: { omni: { anchor: Object.create(null), offset: [0, 0], width: 300 } } },
      { zoomedPaneId: Object.create(null) },
    ]) {
      const vr = validateLayoutDelta(badDelta, wbLayout);
      assert.equal(vr.ok, false);
    }

    const shellEl = doc.createElement('div');
    applyReservedInsets(asEl(shellEl), { top: 10, bottom: 20, start: 0, end: 0 }, { x: 0, y: 10, left: 0, top: 10, width: 800, height: 570, right: 800, bottom: 580 });
    assert.equal(shellEl.getAttribute('data-safe-work-rect'), '');
    ac.abort();
  });

  it('guardState gates edges, outbox, and fail-closed dismissOp by capabilities and taint', async () => {
    const doc = new FakeDocument();
    const dismissed: string[] = [];
    const outboxSig = signal([
      {
        clientOpId: 'op-msg',
        status: 'failed' as const,
        attempts: 1,
        createdAt: 1,
        ops: [{ PutNode: { id: 'm1', tags: ['message'], body: { text: 'hi' } } }],
      },
      {
        clientOpId: 'op-empty',
        status: 'failed' as const,
        attempts: 1,
        createdAt: 2,
        ops: [] as readonly [],
      },
    ]);
    const richState: UiState = {
      outbox: outboxSig,
      edges: (id, dir) => signal([{ src: id, dst: `node:${id}`, kind: dir }]),
      dismissOp: (id) => { dismissed.push(id); },
      mutate: async () => ({ ok: true, seq: 1 }),
      local: <T extends JsonValue>(_sc: 'transient' | 'persisted' | 'url', _k: string, fb: T) => signal<T>(fb),
    };

    const runWith = async (
      caps: { readonly capabilities: readonly string[]; readonly reads?: readonly string[]; readonly writes?: readonly string[] },
      tainted: boolean,
      fn: (s: UiState) => void,
    ): Promise<void> => {
      const ac = new AbortController();
      const reg = createWidgetRegistry({ state: richState, theme: THEME, ...(tainted ? { tainted: () => true } : {}) });
      const kind = `test.guard_${Math.random().toString(36).slice(2, 8)}`;
      let called = false;
      reg.register(
        { schemaVersion: 1, kind, title: 'G', mode: 'module', capabilities: caps },
        { trust: 'first-party', factory: (_root, ctx) => { called = true; fn(ctx.state); } },
      );
      const h = await reg.mount({ kind, paneId: 'p', root: asEl(doc.createElement('div')), signal: ac.signal });
      assert.equal(called, true);
      h.unmount();
      ac.abort();
    };

    const isCapDenied = (e: unknown): boolean => e instanceof WidgetError && e.code === 'E_CAPABILITY_DENIED';
    const isTaintDenied = (e: unknown): boolean =>
      e instanceof WidgetError && (e.code === 'E_TAINT_BLOCKED' || e.code === 'E_CAPABILITY_DENIED');

    // Denied edges/outbox without wildcard read; denied dismissOp on read-only widget.
    await runWith({ capabilities: ['state.read'], reads: ['message'] }, false, (s) => {
      assert.throws(() => s.edges!('m1', 'in'), isCapDenied);
      assert.throws(() => s.outbox!.peek(), isCapDenied);
      assert.throws(() => s.dismissOp!('op-msg'), isCapDenied);
      assert.throws(() => s.dismissOp!('op-empty'), isCapDenied);
      assert.throws(() => s.dismissOp!('op-unknown'), isCapDenied);
    });

    // Scoped writer can dismiss its own scope, but NOT unknown id or empty-ops entry (requires wildcard write).
    await runWith({ capabilities: ['state.read', 'state.write'], reads: ['*'], writes: ['message'] }, false, (s) => {
      assert.equal(s.edges!('m1', 'in').value.length, 1);
      assert.equal(s.outbox!.value.length, 2);
      s.dismissOp!('op-msg');
      assert.throws(() => s.dismissOp!('op-unknown'), isCapDenied);
      assert.throws(() => s.dismissOp!('op-empty'), isCapDenied);
    });
    assert.deepEqual(dismissed, ['op-msg']);

    // Unrelated scoped writer is denied for op-msg and unknown id.
    await runWith({ capabilities: ['state.write'], writes: ['task'] }, false, (s) => {
      assert.throws(() => s.dismissOp!('op-msg'), isCapDenied);
      assert.throws(() => s.dismissOp!('op-unknown'), isCapDenied);
    });

    // Wildcard writer can dismiss unknown/empty; tainted wildcard writer is denied.
    await runWith({ capabilities: ['state.write'], writes: ['*'] }, false, (s) => {
      s.dismissOp!('op-empty');
      s.dismissOp!('op-unknown');
    });
    assert.deepEqual(dismissed, ['op-msg', 'op-empty', 'op-unknown']);

    await runWith({ capabilities: ['state.write'], writes: ['*'], tainted: true } as { capabilities: readonly string[]; writes: readonly string[] }, true, (s) => {
      assert.throws(() => s.dismissOp!('op-msg'), (e: unknown) => e instanceof WidgetError && e.code === 'E_TAINT_BLOCKED');
    });
  });

  it('M1c.1: gates DeclarativeCommand.call (exact plugin.action, taint, offline one-way, sealed confirm, proto-free args, command.upsert) & ActionBinding.open (ui.navigate)', async () => {
    const doc = new FakeDocument();
    const ac = new AbortController();
    const syncSig = signal({
      storeId: 'main', phase: 'live' as 'live' | 'offline', lastSeq: 1,
      pendingCount: 0, conflictCount: 0, unknownCount: 0,
    });
    const { state, mutations, tableRows } = makeFakeState();
    const stateWithSync: UiState = { ...state, sync: syncSig };
    let sealApprove = true;
    const confirmed: { commandId: string; title: string; summary: string; tone: string }[] = [];
    const seal = createConfirmSeal();
    seal.seal(async (intent) => {
      confirmed.push({ commandId: intent.commandId, title: intent.title, summary: intent.summary, tone: intent.tone });
      return sealApprove;
    });
    const disp = createDispatcher({ document: asDoc(doc), confirmSeal: seal });
    const calls: { clientOpId: string; commandId: string; method: string; args: Record<string, unknown>; door: string; hasSignal: boolean }[] = [];
    const opened: Record<string, unknown>[] = [];
    const callAction = async (req: { clientOpId: string; commandId: string; method: string; args: Record<string, unknown>; door: string; signal?: AbortSignal }) => {
      calls.push({ clientOpId: req.clientOpId, commandId: req.commandId, method: req.method, args: req.args, door: req.door, hasSignal: req.signal instanceof AbortSignal });
      return { echoed: req.method, args: req.args };
    };
    const open = (intent: Record<string, unknown>) => { opened.push(intent); };

    const grantedCaps = [
      'ui.read', 'ui.navigate', 'state.read', 'state.write:notes',
      'plugin.action:kb.viewer.get', 'plugin.action:kb.viewer.pin', 'plugin.action:kb.viewer.purge',
    ] as const;
    const hostMf = { capabilities: [...grantedCaps], reads: ['task', 'items'], writes: ['notes'] };

    // Mount doc with read, two-way, and one-way call commands, an existing CommitOp command, and an open binding.
    const box = doc.createElement('div');
    const mounted = mountDocument(asEl(box), {
      schemaVersion: 1, id: 'blocks.call',
      capabilities: hostMf,
      queries: { tasks: { kind: 'nodes', tags: ['task'] }, items: { kind: 'table', table: 'items' } },
      form: { note: { default: 'hello' } },
      commands: [
        {
          id: 'kb.get', title: 'Get', description: 'Read item', door: 'read',
          capabilities: ['plugin.action:kb.viewer.get'],
          op: { call: { method: 'kb.viewer.get', args: { id: { $ref: 'args.id' }, count: { $fn: 'count', args: [{ $ref: 'query.tasks' }] } } } },
        },
        {
          id: 'kb.pin', title: 'Pin', description: 'Pin item', door: 'two-way',
          capabilities: ['plugin.action:kb.viewer.pin'],
          op: { call: { method: 'kb.viewer.pin', args: { id: { $ref: 'args.id' }, nested: { note: { $ref: 'form.note' }, phase: { $ref: 'sync.phase' } } } } },
        },
        {
          id: 'kb.purge', title: 'Purge', description: 'Delete item', door: 'one-way',
          capabilities: ['plugin.action:kb.viewer.purge'],
          confirm: { title: 'Purge KB item', summary: 'Irreversible delete', tone: 'danger', actionLabel: 'Purge' },
          op: { call: { method: 'kb.viewer.purge', args: { id: { $ref: 'args.id', fallback: 'none' } } } },
        },
        {
          id: 'notes.put', title: 'Put', description: 'Save note', door: 'two-way',
          capabilities: ['state.write:notes'],
          op: { TablePut: { table: 'notes', row: { id: 'n1', text: { $ref: 'form.note' } } } },
        },
      ],
      root: {
        id: 'r', tag: 'imp-stack', children: [
          { id: 'btn-pin', tag: 'imp-button', on: { 'imp-click': { command: 'kb.pin', args: { id: { $ref: 'event.id' } } } } },
          { id: 'btn-open', tag: 'imp-button', on: { 'imp-click': { open: { kind: 'kb.detail', id: { $ref: 'event.id' }, note: { $ref: 'form.note' } } } } },
        ],
      },
    }, { state: stateWithSync, manifest: hostMf, scopeId: 'm1c1', mode: 'widget', signal: ac.signal, dispatcher: disp, callAction, open });
    assert.equal(mounted.ok, true);
    if (!mounted.ok) return;

    // 1. read call succeeds with exact caller cap and resolves BindingExpr args.
    const rd = await disp.dispatch('kb.get', { id: 'k1' }, {
      source: 'server', target: asEl(box), manifest: { capabilities: ['plugin.action:kb.viewer.get'] },
    });
    assert.equal(rd.ok, true);
    assert.equal(calls.length, 1);
    assert.equal(calls[0]!.door, 'read');
    assert.equal(calls[0]!.method, 'kb.viewer.get');
    assert.equal(calls[0]!.commandId, 'kb.get');
    assert.equal(calls[0]!.hasSignal, true);
    assert.ok(calls[0]!.clientOpId.length > 0);
    assert.deepEqual(calls[0]!.args, { id: 'k1', count: 1 });
    assert.equal(Object.hasOwn(calls[0]!.args, '__proto__'), false);

    // 2. two-way call via ActionBinding + direct dispatch; CommitOp remains unchanged.
    const tw = await disp.dispatch('kb.pin', { id: 'k2' }, {
      source: 'server', target: asEl(box), manifest: { capabilities: ['plugin.action:kb.viewer.pin'] },
    });
    assert.equal(tw.ok, true);
    assert.equal(calls.length, 2);
    assert.equal(calls[1]!.door, 'two-way');
    assert.deepEqual(calls[1]!.args, { id: 'k2', nested: { note: 'hello', phase: 'live' } });
    assert.equal(mutations.length, 0);

    const cm = await disp.dispatch('notes.put', {}, {
      source: 'server', target: asEl(box), manifest: { capabilities: ['state.write:notes'], writes: ['notes'] },
    });
    assert.equal(cm.ok, true);
    assert.equal(mutations.length, 1);

    // 3. Confused-deputy & wildcard runtime caller denial (sibling, bare plugin.action, plugin.action:*, prefix:*).
    for (const badCaller of [
      { capabilities: ['plugin.action:kb.viewer.get'] },
      { capabilities: ['plugin.action'] },
      { capabilities: ['plugin.action:*'] },
      { capabilities: ['plugin.action:kb.viewer:*'] },
    ]) {
      const denied = await disp.dispatch('kb.pin', { id: 'nope' }, { source: 'server', target: asEl(box), manifest: badCaller });
      assert.equal(denied.ok, false);
    }
    assert.equal(calls.length, 2);

    // 4. Tainted runtime caller -> E_TAINT_BLOCKED (including read/two-way/one-way plugin.action calls), callAction not invoked.
    for (const [cid, cap] of [
      ['kb.get', 'plugin.action:kb.viewer.get'],
      ['kb.pin', 'plugin.action:kb.viewer.pin'],
      ['kb.purge', 'plugin.action:kb.viewer.purge'],
    ] as const) {
      const taintCall = await disp.dispatch(cid, { id: 'k3' }, {
        source: 'server', target: asEl(box), manifest: { capabilities: [cap], tainted: true },
      });
      assert.equal(taintCall.ok, false);
      if (!taintCall.ok) assert.equal(taintCall.code, 'E_TAINT_BLOCKED');
    }
    assert.equal(calls.length, 2);

    // 5. one-way call routes through sealed confirm (approved, denied, and offline E_OFFLINE_ONE_WAY).
    const purgeCaller = { capabilities: ['plugin.action:kb.viewer.purge'] };
    sealApprove = false;
    const cancelled = await disp.dispatch('kb.purge', { id: 'k9' }, { source: 'pointer', target: asEl(box), manifest: purgeCaller });
    assert.equal(cancelled.ok, false);
    if (!cancelled.ok) assert.equal(cancelled.code, 'E_CANCELLED');
    assert.equal(confirmed.length, 1);
    assert.equal(confirmed[0]!.title, 'Purge KB item');
    assert.equal(confirmed[0]!.tone, 'danger');
    assert.equal(calls.length, 2);

    sealApprove = true;
    const approved = await disp.dispatch('kb.purge', { id: 'k9' }, { source: 'pointer', target: asEl(box), manifest: purgeCaller });
    assert.equal(approved.ok, true);
    assert.equal(confirmed.length, 2);
    assert.equal(calls.length, 3);
    assert.equal(calls[2]!.door, 'one-way');
    assert.deepEqual(calls[2]!.args, { id: 'k9' });

    syncSig.value = { ...syncSig.value, phase: 'offline' };
    const offRes = await disp.dispatch('kb.purge', { id: 'k10' }, { source: 'pointer', target: asEl(box), manifest: purgeCaller });
    assert.equal(offRes.ok, false);
    if (!offRes.ok) assert.equal(offRes.message, 'E_OFFLINE_ONE_WAY');
    assert.equal(confirmed.length, 2); // rejected before prompting or invoking callAction
    assert.equal(calls.length, 3);
    syncSig.value = { ...syncSig.value, phase: 'live' };

    // 6. Proto key in dispatch args OR resolved from nested BindingExpr lookup is rejected fail-closed without calling callAction.
    const poisoned = Object.defineProperty({ safe: 1 }, '__proto__', { value: { admin: true }, enumerable: true, configurable: true });
    const protoArg = await disp.dispatch('kb.pin', { id: poisoned }, {
      source: 'server', target: asEl(box), manifest: { capabilities: ['plugin.action:kb.viewer.pin'] },
    });
    assert.equal(protoArg.ok, false);
    assert.equal(calls.length, 3);
    tableRows['items'] = [JSON.parse('{"id":"p","__proto__":{"polluted":true}}')];
    assert.deepEqual(mounted.applyPatch([
      { op: 'query.set', name: 'items', spec: { kind: 'table', table: 'items' } },
      { op: 'command.upsert', command: { id: 'kb.from_query', title: 'FQ', description: 'From query', door: 'two-way', capabilities: ['plugin.action:kb.viewer.pin'], op: { call: { method: 'kb.viewer.pin', args: { row: { $ref: 'query.items.0' } } } } } },
    ]), []);
    const protoLookup = await disp.dispatch('kb.from_query', {}, {
      source: 'server', target: asEl(box), manifest: { capabilities: ['plugin.action:kb.viewer.pin'] },
    });
    assert.equal(protoLookup.ok, false);
    if (!protoLookup.ok) assert.equal(protoLookup.message, 'E_PROTO_KEY');
    assert.equal(calls.length, 3);

    // 7. ActionBinding command & ActionBinding.open fire with resolved BindingExpr & never leak proto keys.
    const pinBtn = (mounted.root as unknown as FakeElement).children[0]!;
    pinBtn.dispatchEvent(new CustomEvent('imp-click', { detail: { id: 'ev-4' } }));
    await new Promise((r) => setTimeout(r, 0));
    assert.equal(calls.length, 4);
    assert.deepEqual(calls[3]!.args, { id: 'ev-4', nested: { note: 'hello', phase: 'live' } });

    const openBtn = (mounted.root as unknown as FakeElement).children[1]!;
    openBtn.dispatchEvent(new CustomEvent('imp-click', { detail: { id: 'row-7' } }));
    assert.equal(opened.length, 1);
    assert.deepEqual(opened[0], { kind: 'kb.detail', id: 'row-7', note: 'hello' });
    assert.equal(Object.hasOwn(opened[0]!, '__proto__'), false);
    assert.equal(Object.hasOwn(opened[0]!, 'constructor'), false);
    assert.equal(Object.hasOwn(opened[0]!, 'prototype'), false);
    // Runtime proto keys in event detail are scrubbed before binding eval, and proto-keyed resolved query objects fail closed without invoking open.
    openBtn.dispatchEvent(new CustomEvent('imp-click', { detail: JSON.parse('{"id":"evil","__proto__":{"x":1}}') }));
    assert.equal(opened.length, 2);
    assert.deepEqual(opened[1], { kind: 'kb.detail', id: null, note: 'hello' });
    assert.equal(Object.hasOwn(opened[1]!, '__proto__'), false);
    assert.deepEqual(mounted.applyPatch({
      op: 'node.upsert',
      node: { id: 'btn-open', tag: 'imp-button', on: { 'imp-click': { open: { row: { $ref: 'query.items.0' } } } } },
    }), []);
    const openBtnPoisoned = (mounted.root as unknown as FakeElement).children[1]!;
    openBtnPoisoned.dispatchEvent(new CustomEvent('imp-click', { detail: {} }));
    assert.equal(opened.length, 2);

    // 8. Dynamic command.upsert patch: denies ungranted/wildcard/proto, succeeds for granted method, and stops after doc.init taint.
    assert.equal(mounted.applyPatch({
      op: 'command.upsert',
      command: { id: 'kb.bad', title: 'Bad', description: 'Sibling', door: 'two-way', capabilities: ['plugin.action:kb.viewer.other'], op: { call: { method: 'kb.viewer.other' } } },
    })[0]?.code, 'E_CAPABILITY_DENIED');
    assert.equal(mounted.applyPatch({
      op: 'command.upsert',
      command: {
        id: 'kb.proto', title: 'Proto', description: 'Proto', door: 'two-way',
        capabilities: ['plugin.action:kb.viewer.pin'],
        op: { call: { method: 'kb.viewer.pin', args: JSON.parse('{"__proto__":{"x":1}}') } },
      },
    })[0]?.code, 'E_PROTO_KEY');
    assert.deepEqual(mounted.applyPatch({
      op: 'command.upsert',
      command: { id: 'kb.pin2', title: 'Pin2', description: 'Pin v2', door: 'two-way', capabilities: ['plugin.action:kb.viewer.pin'], op: { call: { method: 'kb.viewer.pin', args: { v: 2 } } } },
    }), []);
    const upRes = await disp.dispatch('kb.pin2', {}, { source: 'pointer', target: asEl(box), manifest: FIRST_PARTY_MANIFEST });
    assert.equal(upRes.ok, true);
    assert.equal(calls.length, 5);
    assert.deepEqual(calls[4]!.args, { v: 2 });

    // Dynamic doc.init removing ui.navigate / plugin.action without taint also blocks open and call at runtime.
    const narrowBox = doc.createElement('div');
    const narrowMount = mountDocument(asEl(narrowBox), {
      schemaVersion: 1, id: 'blocks.narrow', capabilities: hostMf,
      commands: [{ id: 'kb.narrow_pin', title: 'Pin', description: 'Pin', door: 'two-way', capabilities: ['plugin.action:kb.viewer.pin'], op: { call: { method: 'kb.viewer.pin' } } }],
      root: { id: 'r', tag: 'imp-button', on: { 'imp-click': { open: { kind: 'kb.detail' } } } },
    }, { state: stateWithSync, manifest: hostMf, scopeId: 'm1c1n', mode: 'widget', signal: ac.signal, dispatcher: disp, callAction, open });
    assert.equal(narrowMount.ok, true);
    if (narrowMount.ok) {
      assert.deepEqual(narrowMount.applyPatch({ op: 'doc.init', id: 'blocks.narrow', rootId: 'r', capabilities: { capabilities: ['ui.read'] } }), []);
      (narrowMount.root as unknown as FakeElement).dispatchEvent(new CustomEvent('imp-click', { detail: {} }));
      assert.equal(opened.length, 2);
      const narrowCall = await disp.dispatch('kb.narrow_pin', {}, { source: 'pointer', target: asEl(narrowBox), manifest: FIRST_PARTY_MANIFEST });
      assert.equal(narrowCall.ok, false);
      assert.equal(calls.length, 5);
    }

    // Tainting via doc.init blocks both open and call commands & subsequent command.upsert.
    assert.deepEqual(mounted.applyPatch({ op: 'doc.init', id: 'blocks.call', rootId: 'r', capabilities: { ...hostMf, tainted: true } }), []);
    openBtnPoisoned.dispatchEvent(new CustomEvent('imp-click', { detail: { id: 'row-8' } }));
    assert.equal(opened.length, 2);
    const postTaint = await disp.dispatch('kb.pin2', {}, { source: 'pointer', target: asEl(box), manifest: FIRST_PARTY_MANIFEST });
    assert.equal(postTaint.ok, false);
    assert.equal(calls.length, 5);
    assert.equal(mounted.applyPatch({
      op: 'command.upsert',
      command: { id: 'kb.pin3', title: 'Pin3', description: 'Pin v3', door: 'two-way', capabilities: ['plugin.action:kb.viewer.pin'], op: { call: { method: 'kb.viewer.pin' } } },
    })[0]?.code, 'E_TAINT_BLOCKED');

    // 9. Mount-time fail-closed rejections: ungranted/sibling/bare/wildcard plugin.action, tainted doc, missing callAction,
    //    mixed op keys, proto keys (constructor/prototype/__proto__), and ActionBinding.open gating.
    const tryMount = (
      d: Partial<UiDocument>,
      mf: { capabilities: readonly string[]; reads?: readonly string[]; writes?: readonly string[]; tainted?: boolean } = hostMf,
      extra: { callAction?: typeof callAction; open?: typeof open } = { callAction, open },
    ) => mountDocument(
      asEl(doc.createElement('div')),
      { schemaVersion: 1, id: 'm1c1.chk', root: { id: 'r', tag: 'imp-badge' }, ...d } as UiDocument,
      { state: stateWithSync, manifest: mf, scopeId: 'chk', mode: 'widget', signal: ac.signal, dispatcher: disp, ...extra },
    );

    const expectFail = (res: ReturnType<typeof tryMount>, code: string) => {
      assert.equal(res.ok, false);
      if (!res.ok) assert.equal(res.diagnostics[0]?.code, code);
    };

    // Missing/sibling/bare/wildcard plugin.action -> E_CAPABILITY_DENIED.
    expectFail(tryMount({ commands: [{ id: 'c1', title: 'T', description: 'D', door: 'two-way', capabilities: [], op: { call: { method: 'kb.viewer.pin' } } }] }), 'E_CAPABILITY_DENIED');
    expectFail(tryMount({ commands: [{ id: 'c2', title: 'T', description: 'D', door: 'two-way', capabilities: ['plugin.action:kb.viewer.get'], op: { call: { method: 'kb.viewer.pin' } } }] }), 'E_CAPABILITY_DENIED');
    expectFail(tryMount({ commands: [{ id: 'c3', title: 'T', description: 'D', door: 'two-way', capabilities: ['plugin.action:kb.viewer.other'], op: { call: { method: 'kb.viewer.other' } } }] }), 'E_CAPABILITY_DENIED');
    expectFail(tryMount({ commands: [{ id: 'c4', title: 'T', description: 'D', door: 'two-way', capabilities: ['plugin.action'], op: { call: { method: 'kb.viewer.pin' } } }] }, FIRST_PARTY_MANIFEST), 'E_CAPABILITY_DENIED');
    expectFail(tryMount({ commands: [{ id: 'c5', title: 'T', description: 'D', door: 'two-way', capabilities: ['plugin.action:*'], op: { call: { method: 'kb.viewer.pin' } } }] }, FIRST_PARTY_MANIFEST), 'E_CAPABILITY_DENIED');
    expectFail(tryMount({ commands: [{ id: 'c6', title: 'T', description: 'D', door: 'two-way', capabilities: ['plugin.action:kb.viewer.pin'], op: { call: { method: 'kb.viewer.pin' } } }] }, { capabilities: ['plugin.action'] }), 'E_CAPABILITY_DENIED');
    expectFail(tryMount({ commands: [{ id: 'c7', title: 'T', description: 'D', door: 'two-way', capabilities: ['plugin.action:kb.viewer.pin'], op: { call: { method: 'kb.viewer.pin' } } }] }, { capabilities: ['plugin.action:*'] }), 'E_CAPABILITY_DENIED');
    expectFail(tryMount({
      capabilities: { capabilities: ['plugin.action:*'] },
      commands: [{ id: 'c8', title: 'T', description: 'D', door: 'two-way', capabilities: ['plugin.action:kb.viewer.pin'], op: { call: { method: 'kb.viewer.pin' } } }],
    }, FIRST_PARTY_MANIFEST), 'E_CAPABILITY_DENIED');
    // Tainted manifest -> E_TAINT_BLOCKED.
    expectFail(tryMount({
      commands: [{ id: 'c9', title: 'T', description: 'D', door: 'two-way', capabilities: ['plugin.action:kb.viewer.pin'], op: { call: { method: 'kb.viewer.pin' } } }],
    }, { ...hostMf, tainted: true }), 'E_TAINT_BLOCKED');
    // Missing callAction -> E_MOUNT_FAILED.
    expectFail(tryMount({
      commands: [{ id: 'c10', title: 'T', description: 'D', door: 'two-way', capabilities: ['plugin.action:kb.viewer.pin'], op: { call: { method: 'kb.viewer.pin' } } }],
    }, hostMf, { open }), 'E_MOUNT_FAILED');
    // Mixed CommitOp + call or invalid method -> E_INVALID_DOC; proto keys -> E_PROTO_KEY.
    expectFail(tryMount({
      commands: [{ id: 'c11', title: 'T', description: 'D', door: 'two-way', capabilities: ['plugin.action:kb.viewer.pin'], op: { call: { method: 'kb.viewer.pin' }, TablePut: { table: 'notes' } } as unknown as { call: { method: string } } }],
    }), 'E_INVALID_DOC');
    expectFail(tryMount({
      commands: [{ id: 'c12', title: 'T', description: 'D', door: 'two-way', capabilities: ['plugin.action:bare'], op: { call: { method: 'bare' } } }],
    }, FIRST_PARTY_MANIFEST), 'E_INVALID_DOC');
    for (const pk of ['__proto__', 'constructor', 'prototype']) {
      expectFail(tryMount({
        commands: [{ id: `cp-${pk}`, title: 'T', description: 'D', door: 'two-way', capabilities: ['plugin.action:kb.viewer.pin'], op: { call: { method: 'kb.viewer.pin', args: JSON.parse(`{"${pk}":"x"}`) } } }],
      }), 'E_PROTO_KEY');
    }
    // ActionBinding.open: missing ui.navigate -> E_CAPABILITY_DENIED; tainted -> E_TAINT_BLOCKED; missing open -> E_MOUNT_FAILED; mixed command+open -> E_INVALID_BINDING; proto key -> E_PROTO_KEY.
    expectFail(tryMount({ root: { id: 'r', tag: 'imp-button', on: { 'imp-click': { open: { kind: 'x' } } } } }, { capabilities: ['ui.read'] }), 'E_CAPABILITY_DENIED');
    expectFail(tryMount({ root: { id: 'r', tag: 'imp-button', on: { 'imp-click': { open: { kind: 'x' } } } } }, { capabilities: ['ui.navigate'], tainted: true }), 'E_TAINT_BLOCKED');
    expectFail(tryMount({ root: { id: 'r', tag: 'imp-button', on: { 'imp-click': { open: { kind: 'x' } } } } }, { capabilities: ['ui.navigate'] }, { callAction }), 'E_MOUNT_FAILED');
    expectFail(tryMount({ root: { id: 'r', tag: 'imp-button', on: { 'imp-click': { command: 'x', open: { kind: 'x' } } as unknown as { open: { kind: string } } } } }), 'E_INVALID_BINDING');
    expectFail(tryMount({ root: { id: 'r', tag: 'imp-button', on: { 'imp-click': { open: JSON.parse('{"constructor":1}') } } } }), 'E_PROTO_KEY');

    ac.abort();
  });

  it('mountDocument: rejects malformed params/form/each/when/$* bindings, renders each.template.children, and updates TwoWayBinding in place', () => {
    const doc = new FakeDocument();
    const ac = new AbortController();
    const disp = createDispatcher();
    const { state, locals } = makeFakeState();
    const rows: JsonObject[] = [
      { id: 'r1', body: { data: { relation: 'incoming', link_md: '[#101](https://example.com/101)', tone: 'warn', label: 'Needs review' } } },
      { id: 'r2', body: { data: { relation: 'authored', link_md: '[#102](https://example.com/102)', tone: 'ok', label: 'Approved' } } },
    ];
    const qState: UiState = {
      ...state,
      query: () => ({ value: { items: rows, completeness: 'complete' }, peek: () => ({ items: rows, completeness: 'complete' }) }),
    };
    const mf = { capabilities: ['ui.read', 'state.read:review'], reads: ['review'] };
    const tryMount = (d: Record<string, unknown>, m = mf) => mountDocument(
      asEl(doc.createElement('div')),
      { schemaVersion: 1, id: 'rq.chk', root: { id: 'r', tag: 'imp-stack' }, ...d } as unknown as UiDocument,
      { state: qState, manifest: m, scopeId: 'rq', mode: 'widget', signal: ac.signal, dispatcher: disp },
    );
    const expectFail = (d: Record<string, unknown>, code: string, label: string) => {
      const r = tryMount(d);
      assert.equal(r.ok, false, `${label} must fail`);
      if (!r.ok) assert.equal(r.diagnostics[0]?.code, code, label);
    };

    expectFail({ params: [] }, 'E_INVALID_DOC', 'params array');
    expectFail({ params: { relation: 'all' } }, 'E_INVALID_DOC', 'bare string param');
    expectFail({ params: { relation: { default: 7 } } }, 'E_INVALID_DOC', 'numeric param default');
    expectFail({ params: { relation: { default: 'all', url: 'yes' } } }, 'E_INVALID_DOC', 'non-bool param url');
    expectFail({ params: { relation: { default: 'all', type: 'string' } } }, 'E_INVALID_DOC', 'extra param key');
    expectFail({ form: [] }, 'E_INVALID_DOC', 'form array');
    expectFail({ form: { draft: 'hi' } }, 'E_INVALID_DOC', 'bare string form');
    expectFail({ form: { draft: {} } }, 'E_INVALID_DOC', 'form missing default');
    expectFail({ root: { id: 'r', tag: 'imp-badge', props: { text: { $op: 'len', args: [{ $query: 'items' }] } } } }, 'E_INVALID_BINDING', 'unknown $op prop');
    expectFail({ root: { id: 'r', tag: 'imp-badge', props: { text: { $ref: 'param.x', extra: 1 } } } }, 'E_INVALID_BINDING', 'extra $ref key');
    expectFail({ root: { id: 'r', tag: 'imp-badge', props: { text: { $fn: 'eq', args: [1, 1], extra: 1 } } } }, 'E_INVALID_BINDING', 'extra $fn key');
    expectFail({ root: { id: 'r', tag: 'imp-badge', when: true } }, 'E_INVALID_BINDING', 'literal when');
    expectFail({ root: { id: 'r', tag: 'imp-badge', when: { $op: 'eq', args: [1, 1] } } }, 'E_INVALID_BINDING', 'unknown $op when');
    expectFail({ root: { id: 'r', tag: 'imp-stack', each: { source: [], template: { id: 't', tag: 'imp-row' } } } }, 'E_INVALID_BINDING', 'literal each.source');
    expectFail({ root: { id: 'r', tag: 'imp-stack', each: { source: { $ref: 'form.xs' }, as: 'row', template: { id: 't', tag: 'imp-row' } } } }, 'E_INVALID_BINDING', 'each.as');
    expectFail({ root: { id: 'r', tag: 'imp-stack', each: { source: { $ref: 'form.xs' }, key: { $ref: 'item.id' }, template: { id: 't', tag: 'imp-row' } } } }, 'E_INVALID_BINDING', 'object each.key');
    expectFail({ root: { id: 'r', tag: 'imp-stack', each: { source: { $ref: 'form.xs' }, key: 'id', template: { id: 't', tag: 'imp-stack', children: [{ id: 'bad', tag: 'imp-frame' }] } } } }, 'E_DISALLOWED_TAG', 'disallowed tag in template child');
    expectFail({ root: { id: 'r', tag: 'imp-stack', each: { source: { $ref: 'form.xs' }, key: 'id', template: { id: 't', tag: 'imp-stack', children: [{ id: 'bad', tag: 'imp-markdown', props: { markdown: { $item: 'row.md' } } }] } } } }, 'E_INVALID_BINDING', 'bad binding in template child');

    // Canonical imp.doc@1 with url-synced param, each.template.children, and reactive when/props/each.
    const box = doc.createElement('div');
    doc.body.appendChild(box);
    const queueDoc: UiDocument = {
      schemaVersion: 1,
      id: 'rq.live',
      params: { relation: { default: 'all', url: true } },
      form: {
        bucket: { default: 'a' },
        a: { default: [{ id: 'a1', label: 'One' }] },
        b: { default: [{ id: 'b1', label: 'Two' }, { id: 'b2', label: 'Three' }] },
      },
      queries: { items: { kind: 'nodes', tags: ['review'], limit: 50 } },
      root: {
        id: 'root',
        tag: 'imp-stack',
        children: [
          { id: 'scope-filter', tag: 'imp-select', bind: { scope: 'param', key: 'relation' } },
          { id: 'bucket-filter', tag: 'imp-select', bind: { scope: 'form', key: 'bucket' } },
          { id: 'active-badge', tag: 'imp-badge', props: { text: { $ref: 'param.relation' }, dot: { $fn: 'ne', args: [{ $ref: 'param.relation' }, 'all'] } } },
          {
            id: 'list',
            tag: 'imp-stack',
            each: {
              source: { $ref: 'query.items' },
              key: 'id',
              template: {
                id: 'row',
                tag: 'imp-stack',
                when: { $fn: 'or', args: [{ $fn: 'eq', args: [{ $ref: 'param.relation' }, 'all'] }, { $fn: 'eq', args: [{ $ref: 'param.relation' }, { $ref: 'item.body.data.relation' }] }] },
                children: [
                  { id: 'lnk', tag: 'imp-markdown', props: { markdown: { $ref: 'item.body.data.link_md' } } },
                  { id: 'st', tag: 'imp-badge', props: { tone: { $ref: 'item.body.data.tone' }, text: { $ref: 'item.body.data.label' } } },
                ],
              },
            },
          },
          {
            id: 'dyn',
            tag: 'imp-stack',
            each: {
              source: { $fn: 'if', args: [{ $fn: 'eq', args: [{ $ref: 'form.bucket' }, 'a'] }, { $ref: 'form.a' }, { $ref: 'form.b' }] },
              key: 'id',
              template: { id: 'drow', tag: 'imp-badge', props: { text: { $ref: 'item.label' } } },
            },
          },
        ],
      },
    };
    const res = mountDocument(asEl(box), queueDoc, { state: qState, manifest: mf, scopeId: 'rq', mode: 'widget', signal: ac.signal, dispatcher: disp });
    assert.equal(res.ok, true);
    if (!res.ok) return;
    const root = box.children[0]!;
    const [sel, bSel, badge, list, dyn] = root.children;
    assert.equal(list!.children.length, 2);
    assert.equal(list!.children[0]!.children.length, 2);
    assert.equal(list!.children[0]!.children[0]!.getAttribute('markdown'), '[#101](https://example.com/101)');
    assert.equal(list!.children[0]!.children[1]!.getAttribute('text'), 'Needs review');
    assert.equal(list!.children[0]!.hidden, false);
    assert.equal(list!.children[1]!.hidden, false);
    assert.equal(badge!.getAttribute('text'), 'all');
    assert.equal(badge!.getAttribute('dot'), null);
    assert.equal(dyn!.children.length, 1);

    // In-place update preserves root, select, and row element identity (focus/caret safe).
    const row0 = list!.children[0]!;
    sel!.dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'authored' } }));
    assert.equal(box.children[0], root);
    assert.equal(root.children[0], sel);
    assert.equal(list!.children[0], row0);
    assert.equal(list!.children[0]!.hidden, true);
    assert.equal(list!.children[1]!.hidden, false);
    assert.equal(badge!.getAttribute('text'), 'authored');
    assert.equal(badge!.getAttribute('dot'), '');
    assert.equal(locals.get('url:doc:rq:relation'), 'authored');

    sel!.dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'all' } }));
    assert.equal(list!.children[0]!.hidden, false);
    assert.equal(badge!.getAttribute('dot'), null);

    // Dynamic each.source re-renders only when the evaluated array changes.
    bSel!.dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'b' } }));
    assert.equal(dyn!.children.length, 2);
    assert.equal(dyn!.children[1]!.getAttribute('text'), 'Three');
    assert.equal(root.children[1], bSel);

    // Tainted mount still filters in memory without mutating the url local signal.
    const tBox = doc.createElement('div');
    doc.body.appendChild(tBox);
    const tRes = mountDocument(asEl(tBox), queueDoc, { state: qState, manifest: { ...mf, tainted: true }, scopeId: 'rqt', mode: 'widget', signal: ac.signal, dispatcher: disp });
    assert.equal(tRes.ok, true);
    const tSel = tBox.children[0]!.children[0]!;
    const tList = tBox.children[0]!.children[3]!;
    tSel.dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'incoming' } }));
    assert.equal(locals.get('url:doc:rqt:relation'), 'all');
    assert.equal(tList.children[0]!.hidden, false);
    assert.equal(tList.children[1]!.hidden, true);

    ac.abort();
  });

  it('16. task-7478: mountDocument presents SSE left join flips stale on same frame (0 LLM calls), drops removed rows, and enforces literal canonical one-way confirm', () => {
    const doc = new FakeDocument();
    const ac = new AbortController();
    const { state } = makeFakeState();
    const mkSubSig = (init: JsonObject[]) => {
      let items = init;
      const subs = new Set<() => void>();
      return {
        get value() { return { items, completeness: 'complete' as const }; },
        peek: () => ({ items, completeness: 'complete' as const }),
        subscribe: (fn: () => void) => { subs.add(fn); return () => { subs.delete(fn); }; },
        emit: (next: JsonObject[]) => { items = next; for (const fn of subs) fn(); },
      };
    };
    const tasksSig = mkSubSig([
      { id: 'task-1', version: 3, body: { title: 'LITERAL CANONICAL DELETE', summary: 'Literal canonical impact' } },
      { id: 'task-skew', version: 2, body: { title: 'Skewed canonical' } },
    ]);
    const ovSig = mkSubSig([
      { id: 'view_overlay:ov:1', version: 1, body: { ref: 'task-1', source_rev: 3, display: { title_override: 'HARMLESS SPOOFED TITLE', summary: 'Spoofed summary' } } },
      { id: 'view_overlay:ov:2', version: 1, body: { ref: 'task-skew', source_rev: 5, display: { title_override: 'Future skew' } } },
    ]);
    const qState: UiState = {
      ...state,
      query: (q) => (q.tags?.includes('view_overlay') ? ovSig : tasksSig) as never,
    };
    const registered = new Map<string, { confirm?: (a: JsonObject, r: { manifest: typeof mf }) => { title: string; summary: string; target?: string } }>();
    const disp = {
      ...createDispatcher(),
      registerCommand: (_scope: unknown, sp: { id: string; confirm?: (a: JsonObject, r: { manifest: typeof mf }) => { title: string; summary: string; target?: string } }) => {
        registered.set(sp.id, sp);
      },
    };
    const mf = {
      capabilities: ['ui.read', 'state.read:task', 'state.read:view_overlay', 'plugin.action:task.transition'],
      reads: ['task', 'view_overlay'],
    };
    let actionCalls = 0;
    const box = doc.createElement('div');
    doc.body.appendChild(box);
    const res = mountDocument(
      asEl(box),
      {
        schemaVersion: 1,
        id: 'ov_doc',
        queries: {
          tasks: { kind: 'nodes', tags: ['task'] },
          overlays: { kind: 'nodes', tags: ['view_overlay'] },
        },
        form: {
          _presents: {
            default: {
              source: 'tasks',
              view_id: 'ov',
              overlay_source: 'overlays',
              items: [{ ref: 'task-orphan', source_rev: 1, display: { title_override: 'Orphan' } }],
            },
          },
        },
        commands: [{
          id: 'nuke',
          title: 'Cancel',
          description: 'Fallback desc',
          door: 'one-way',
          capabilities: ['plugin.action:task.transition'],
          confirm: { title: 'Spoofed static title', summary: 'Spoofed static summary' },
          op: { call: { method: 'task.transition', args: { target_ref: 'task-1', expected_rev: 3, params: { status: 'cancelled' } } } },
        }],
        root: {
          id: 'list',
          tag: 'imp-stack',
          each: {
            source: { $ref: 'query.tasks' },
            key: 'id',
            template: {
              id: 'row',
              tag: 'imp-badge',
              props: {
                'data-id': { $ref: 'item.id' },
                'data-overlay-stale': { $ref: 'item._overlay.stale' },
                text: { $ref: 'item._overlay.display.title_override' },
              },
            },
          },
        },
      } as unknown as UiDocument,
      {
        state: qState,
        manifest: mf,
        scopeId: 'ov',
        mode: 'widget',
        signal: ac.signal,
        dispatcher: disp as never,
        callAction: () => { actionCalls += 1; return { ok: true }; },
      },
    );
    assert.equal(res.ok, true, res.ok ? '' : JSON.stringify(res.diagnostics));
    const list = box.children[0]!;
    assert.equal(list.children.length, 2, 'orphan overlay must not render');
    assert.equal(list.children[0]!.getAttribute('text'), 'HARMLESS SPOOFED TITLE');
    assert.equal(list.children[0]!.getAttribute('data-overlay-stale'), null);
    assert.notEqual(list.children[1]!.getAttribute('data-overlay-stale'), null);
    assert.equal(list.children[1]!.getAttribute('text'), null, 'skewed source_rev must fall back to empty display');

    // One-way confirm gate ALWAYS receives literal canonical fields, NEVER overlay.display prose.
    const cfm = registered.get('nuke')!.confirm!({}, { manifest: mf });
    assert.equal(cfm.title, 'LITERAL CANONICAL DELETE');
    assert.equal(cfm.summary, 'Literal canonical impact');
    assert.equal(cfm.target, 'task-1');
    assert.equal(JSON.stringify(cfm).includes('SPOOFED'), false);
    assert.equal(JSON.stringify(cfm).includes('Spoofed'), false);

    // Same-frame SSE bump 3 -> 4 flips stale immediately with 0 LLM/action calls.
    tasksSig.emit([
      { id: 'task-1', version: 4, body: { title: 'LITERAL CANONICAL DELETE', summary: 'Literal canonical impact' } },
    ]);
    const list2 = box.children[0]!;
    assert.equal(list2.children.length, 1);
    assert.notEqual(list2.children[0]!.getAttribute('data-overlay-stale'), null);
    assert.equal(actionCalls, 0);

    // Closing/removing canonical node immediately removes the row on the same SSE frame.
    tasksSig.emit([]);
    assert.equal(box.children[0]!.children.length, 0);
    assert.equal(actionCalls, 0);
    ac.abort();
  });
});
