/**
 * Pure-Node unit tests for inactive-pane containment helpers and pauseable ResizeObserver
 * wiring in clients/web/components/scroll_helpers.ts and ui/components/pane.css.
 */
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');

interface FakeMutationRecord {
  readonly target: FakeNode;
  readonly attributeName: string | null;
}

class FakeNode {
  readonly nodeType = 1;
  readonly tagName: string;
  isConnected = true;
  hidden = false;
  inert = false;
  clientWidth = 400;
  clientHeight = 300;
  scrollWidth = 400;
  scrollHeight = 1200;
  scrollTop = 0;
  parentElement: FakeNode | null = null;
  readonly children: FakeNode[] = [];
  ownerDocument: FakeDoc | null = null;
  blurred = 0;
  private readonly _attrs = new Map<string, string>();
  private readonly _listeners = new Map<string, Set<(ev: unknown) => void>>();

  constructor(tag: string, doc?: FakeDoc) {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc ?? null;
  }

  get firstChild(): FakeNode | null {
    return this.children[0] ?? null;
  }

  append(...kids: FakeNode[]): void {
    for (const k of kids) {
      k.parentElement = this;
      k.ownerDocument = this.ownerDocument;
      this.children.push(k);
    }
  }

  contains(other: unknown): boolean {
    if (!(other instanceof FakeNode)) return false;
    for (let cur: FakeNode | null = other; cur; cur = cur.parentElement) {
      if (cur === this) return true;
    }
    return false;
  }

  compareDocumentPosition(other: FakeNode): number {
    if (this === other) return 0;
    const order: FakeNode[] = [];
    const walk = (n: FakeNode): void => { order.push(n); for (const c of n.children) walk(c); };
    let root: FakeNode = this;
    while (root.parentElement) root = root.parentElement;
    walk(root);
    const ai = order.indexOf(this), bi = order.indexOf(other);
    if (ai < 0 || bi < 0) return 0;
    return bi < ai ? 2 : 4;
  }

  hasAttribute(name: string): boolean {
    if (name === 'hidden') return this.hidden || this._attrs.has('hidden');
    if (name === 'inert') return this.inert || this._attrs.has('inert');
    return this._attrs.has(name);
  }

  getAttribute(name: string): string | null {
    if (name === 'hidden') return this.hidden ? (this._attrs.get('hidden') ?? '') : null;
    if (name === 'inert') return this.inert ? (this._attrs.get('inert') ?? '') : null;
    return this._attrs.get(name) ?? null;
  }

  setAttribute(name: string, value: string): void {
    this._attrs.set(name, value);
    if (name === 'hidden') this.hidden = true;
    if (name === 'inert') this.inert = true;
    this.ownerDocument?.queueMutation(this, name);
  }

  removeAttribute(name: string): void {
    this._attrs.delete(name);
    if (name === 'hidden') this.hidden = false;
    if (name === 'inert') this.inert = false;
    this.ownerDocument?.queueMutation(this, name);
  }

  blur(): void {
    this.blurred++;
    if (this.ownerDocument?.activeElement === this) this.ownerDocument.activeElement = null;
  }

  addEventListener(type: string, fn: (ev: unknown) => void, opts?: { signal?: AbortSignal }): void {
    if (opts?.signal?.aborted) return;
    let set = this._listeners.get(type);
    if (!set) { set = new Set(); this._listeners.set(type, set); }
    set.add(fn);
    opts?.signal?.addEventListener('abort', () => set?.delete(fn), { once: true });
  }

  removeEventListener(type: string, fn: (ev: unknown) => void): void {
    this._listeners.get(type)?.delete(fn);
  }

  emit(type: string, ev: unknown = {}): void {
    for (const fn of [...(this._listeners.get(type) ?? [])]) fn(ev);
  }
}

class FakeMO {
  static instances: FakeMO[] = [];
  readonly cb: (records: FakeMutationRecord[]) => void;
  target: FakeNode | null = null;
  filter: Set<string> | null = null;
  active = false;
  pending: FakeMutationRecord[] = [];

  constructor(cb: (records: FakeMutationRecord[]) => void) {
    this.cb = cb;
    FakeMO.instances.push(this);
  }

  observe(target: FakeNode, opts?: { attributeFilter?: string[] }): void {
    this.target = target;
    this.filter = opts?.attributeFilter ? new Set(opts.attributeFilter) : null;
    this.active = true;
  }

  disconnect(): void {
    this.active = false;
    this.pending = [];
  }
}

class FakeRO {
  static instances: FakeRO[] = [];
  readonly cb: (entries: ResizeObserverEntry[]) => void;
  readonly targets = new Set<unknown>();
  disconnects = 0;

  constructor(cb: (entries: ResizeObserverEntry[]) => void) {
    this.cb = cb;
    FakeRO.instances.push(this);
  }

  observe(target: unknown): void {
    this.targets.add(target);
  }

  unobserve(target: unknown): void {
    this.targets.delete(target);
  }

  disconnect(): void {
    this.targets.clear();
    this.disconnects++;
  }
}

class FakeDoc {
  readonly nodeType = 9;
  readonly documentElement: FakeNode;
  activeElement: FakeNode | null = null;
  hidden = false;
  defaultView: unknown = null;

  constructor() {
    this.documentElement = new FakeNode('html', this);
  }

  queueMutation(target: FakeNode, attributeName: string): void {
    for (const mo of FakeMO.instances) {
      if (!mo.active || !mo.target || !mo.target.contains(target)) continue;
      if (mo.filter && !mo.filter.has(attributeName)) continue;
      mo.pending.push({ target, attributeName });
    }
  }

  flushMutations(): void {
    for (const mo of [...FakeMO.instances]) {
      if (!mo.active || !mo.pending.length) continue;
      const batch = mo.pending;
      mo.pending = [];
      mo.cb(batch);
    }
  }
}

function mkEntry(target: FakeNode, w: number, h: number): ResizeObserverEntry {
  return {
    target: target as unknown as Element,
    borderBoxSize: [{ inlineSize: w, blockSize: h }],
    contentRect: { width: w, height: h },
  } as unknown as ResizeObserverEntry;
}

describe('inactive-pane containment & pauseable ResizeObserver (unit)', () => {
  let hook: ReturnType<typeof registerHooks>;
  let prevRo: unknown;
  let prevMo: unknown;
  let helpers: typeof import('../components/scroll_helpers');

  before(async () => {
    hook = registerHooks({
      resolve(specifier, context, nextResolve) {
        if (specifier.startsWith('../core/') && specifier.endsWith('.js') && context.parentURL?.includes('/clients/web/components/dist/')) {
          return nextResolve(specifier.replace('../core/', '../../core/dist/'), context);
        }
        return nextResolve(specifier, context);
      },
    });
    const g = globalThis as Record<string, unknown>;
    prevRo = g['ResizeObserver'];
    prevMo = g['MutationObserver'];
    g['ResizeObserver'] = FakeRO;
    g['MutationObserver'] = FakeMO;
    helpers = (await import('../components/dist/scroll_helpers.js')) as typeof import('../components/scroll_helpers');
  });

  after(() => {
    hook.deregister();
    const g = globalThis as Record<string, unknown>;
    if (prevRo === undefined) delete g['ResizeObserver']; else g['ResizeObserver'] = prevRo;
    if (prevMo === undefined) delete g['MutationObserver']; else g['MutationObserver'] = prevMo;
  });

  it('declares content-visibility: hidden and layout/style/paint containment on inactive imp-pane CSS only', () => {
    const css = readFileSync(join(UI_DIR, 'components', 'pane.css'), 'utf8');
    const rule = /:scope:is\(\[hidden\],\s*\[data-pane-inactive='true'\],\s*\[data-detail-hidden='true'\]\)\s*\{([^}]+)\}/.exec(css);
    assert.ok(rule, 'pane.css missing inactive containment rule');
    assert.match(rule[1]!, /content-visibility:\s*hidden\b/);
    assert.match(rule[1]!, /contain:\s*layout style paint\b/);
    assert.match(rule[1]!, /visibility:\s*hidden\b/);
    assert.match(rule[1]!, /pointer-events:\s*none\b/);
    assert.match(css, /:scope\[hidden\]\s*\{\s*display:\s*none;\s*\}/);
    const base = /:scope\s*\{([^}]+)\}/.exec(css);
    assert.ok(base);
    assert.doesNotMatch(base[1]!, /\bcontain\s*:/, 'active imp-pane must not trap fixed descendants with contain');
  });

  it('treats imp-split[data-detail-hidden="true"] primary pane as active while hiding detail pane', () => {
    const doc = new FakeDoc();
    const split = new FakeNode('imp-split', doc);
    const primary = new FakeNode('imp-pane', doc);
    const primaryChild = new FakeNode('imp-feed', doc);
    const detail = new FakeNode('imp-pane', doc);
    const detailChild = new FakeNode('imp-feed', doc);
    primary.append(primaryChild);
    detail.append(detailChild);
    split.append(primary, detail);
    doc.documentElement.append(split);

    split.setAttribute('data-detail-hidden', 'true');
    detail.setAttribute('data-detail-hidden', 'true');

    assert.equal(helpers.isSelfInactivePane(split as unknown as Element), false);
    assert.equal(helpers.isInInactivePane(split as unknown as Element), false);
    assert.equal(helpers.isInInactivePane(primary as unknown as Element), false);
    assert.equal(helpers.isInInactivePane(primaryChild as unknown as Element), false);
    assert.equal(helpers.isSelfInactivePane(detail as unknown as Element), true);
    assert.equal(helpers.isInInactivePane(detailChild as unknown as Element), true);

    split.setAttribute('data-pane-inactive', 'true');
    assert.equal(helpers.isInInactivePane(primaryChild as unknown as Element), true);
    split.removeAttribute('data-pane-inactive');
    assert.equal(helpers.isInInactivePane(primaryChild as unknown as Element), false);

    const wrap = new FakeNode('div', doc);
    const nested = new FakeNode('imp-list', doc);
    wrap.append(nested);
    wrap.setAttribute('data-detail-hidden', 'true');
    assert.equal(helpers.isInInactivePane(nested as unknown as Element), true);
  });

  it('disconnects ROs on hide, resumes in ancestor-before-descendant order, short-circuits 0-size, and shares 1 ref-counted MO', () => {
    FakeMO.instances = [];
    FakeRO.instances = [];
    const doc = new FakeDoc();
    const pane = new FakeNode('imp-pane', doc);
    const split = new FakeNode('imp-split', doc);
    const feed = new FakeNode('imp-feed', doc);
    const row1 = new FakeNode('div', doc);
    const row2 = new FakeNode('div', doc);
    feed.append(row1, row2);
    split.append(feed);
    pane.append(split);
    doc.documentElement.append(pane);

    const events: string[] = [];
    // Register child before parent to prove document-order resume sorting.
    const feedObs = helpers.createVisibleResizeObserver(
      feed as unknown as Element,
      (es) => events.push(`feed:resize:${es.length}`),
      {
        probe: feed as unknown as Element,
        onHide: () => events.push('feed:hide'),
        onResume: () => events.push('feed:resume'),
      },
    );
    feedObs.observe(feed as unknown as Element);
    feedObs.observe(row1 as unknown as Element);

    const splitObs = helpers.createVisibleResizeObserver(
      split as unknown as Element,
      (es) => events.push(`split:resize:${es.length}`),
      {
        probe: split as unknown as Element,
        onHide: () => events.push('split:hide'),
        onResume: () => events.push('split:resume'),
      },
    );
    splitObs.observe(split as unknown as Element);

    assert.equal(FakeMO.instances.length, 1);
    assert.equal(FakeMO.instances[0]!.active, true);
    const [feedRo, splitRo] = FakeRO.instances as [FakeRO, FakeRO];
    assert.equal(feedRo.targets.size, 2);
    assert.equal(splitRo.targets.size, 1);

    // Zero-sized secondary target does not pause the probe; zero-sized probe unobserves secondary targets.
    feedRo.cb([mkEntry(row1, 0, 0)]);
    assert.deepEqual(events, []);
    assert.equal(feedRo.targets.size, 2);

    feedRo.cb([mkEntry(feed, 0, 0), mkEntry(row1, 0, 0)]);
    assert.deepEqual(events, ['feed:hide']);
    assert.equal(feedRo.targets.size, 1);
    assert.equal(feedRo.targets.has(feed), true);

    // Adding a row while 0-sized defers observation until probe becomes non-zero.
    feedObs.observe(row2 as unknown as Element);
    assert.equal(feedRo.targets.size, 1);
    feedRo.cb([mkEntry(feed, 375, 0)]);
    assert.deepEqual(events, ['feed:hide']);

    feedRo.cb([mkEntry(feed, 375, 500)]);
    assert.deepEqual(events, ['feed:hide', 'feed:resize:1']);
    assert.equal(feedRo.targets.size, 3);

    // Attribute hide via syncPaneContainment synchronously pauses all descendants and clears RO targets.
    events.length = 0;
    pane.setAttribute('data-pane-inactive', 'true');
    assert.equal(helpers.syncPaneContainment(pane as unknown as HTMLElement), true);
    assert.equal(feedObs.paused, true);
    assert.equal(splitObs.paused, true);
    assert.equal(feedRo.targets.size, 0);
    assert.equal(splitRo.targets.size, 0);
    doc.flushMutations();
    assert.deepEqual(events.sort(), ['feed:hide', 'split:hide']);

    // Stale callback while paused is a zero-cost no-op.
    events.length = 0;
    feedRo.cb([mkEntry(feed, 1440, 900)]);
    assert.deepEqual(events, []);

    // Reveal resumes split before feed and re-observes all tracked targets.
    pane.removeAttribute('data-pane-inactive');
    assert.equal(helpers.syncPaneContainment(pane as unknown as HTMLElement), false);
    doc.flushMutations();
    assert.deepEqual(events, ['split:resume', 'feed:resume']);
    assert.equal(feedRo.targets.size, 3);
    assert.equal(splitRo.targets.size, 1);

    // Shared MO stays alive until the final subscriber disconnects.
    feedObs.disconnect();
    assert.equal(FakeMO.instances[0]!.active, true);
    assert.equal(feedRo.targets.size, 0);
    splitObs.disconnect();
    assert.equal(FakeMO.instances[0]!.active, false);
    assert.equal(splitRo.targets.size, 0);
  });

  it('syncPaneContainment blurs focused descendant and preserves caller-owned inert/aria-hidden', () => {
    const doc = new FakeDoc();
    const pane = new FakeNode('imp-pane', doc);
    const btn = new FakeNode('button', doc);
    pane.append(btn);
    doc.documentElement.append(pane);
    doc.activeElement = btn;

    pane.setAttribute('data-pane-inactive', 'true');
    helpers.syncPaneContainment(pane as unknown as HTMLElement);
    assert.equal(btn.blurred, 1);
    assert.equal(doc.activeElement, null);
    assert.equal(pane.inert, true);
    assert.equal(pane.getAttribute('aria-hidden'), 'true');

    pane.removeAttribute('data-pane-inactive');
    helpers.syncPaneContainment(pane as unknown as HTMLElement);
    assert.equal(pane.inert, false);
    assert.equal(pane.getAttribute('aria-hidden'), null);

    // Caller-owned inert and aria-hidden="false" survive an inactive round-trip.
    pane.inert = true;
    pane.setAttribute('aria-hidden', 'false');
    pane.setAttribute('data-detail-hidden', 'true');
    helpers.syncPaneContainment(pane as unknown as HTMLElement);
    assert.equal(pane.inert, true);
    assert.equal(pane.getAttribute('aria-hidden'), 'true');

    pane.setAttribute('data-detail-hidden', 'false');
    helpers.syncPaneContainment(pane as unknown as HTMLElement);
    assert.equal(pane.inert, true);
    assert.equal(pane.getAttribute('aria-hidden'), 'false');
  });

  it('attachKeyboardScrollAnchor skips layout reads and pauses RO while inside an inactive pane', () => {
    FakeMO.instances = [];
    FakeRO.instances = [];
    const doc = new FakeDoc();
    const pane = new FakeNode('imp-pane', doc);
    const sc = new FakeNode('div', doc);
    let chReads = 0;
    let ch = 600;
    Object.defineProperty(sc, 'clientHeight', { get() { chReads++; return ch; } });
    pane.append(sc);
    doc.documentElement.append(pane);

    const win = new FakeNode('window');
    let gcsCalls = 0;
    Object.assign(win, {
      innerWidth: 443,
      innerHeight: 862,
      document: doc,
      visualViewport: null,
      matchMedia: () => ({ matches: true }),
      getComputedStyle: () => { gcsCalls++; return { position: 'static', getPropertyValue: () => '' }; },
    });
    doc.defaultView = win;

    pane.setAttribute('hidden', '');
    const ac = new AbortController();
    const handle = helpers.attachKeyboardScrollAnchor(sc as unknown as HTMLElement, { signal: ac.signal });
    assert.equal(chReads, 0);
    assert.equal(gcsCalls, 0);
    assert.equal(FakeRO.instances[0]!.targets.size, 0);

    ch = 400;
    win.emit('resize');
    assert.equal(handle.sync(), false);
    assert.equal(chReads, 0);
    assert.equal(gcsCalls, 0);

    pane.removeAttribute('hidden');
    doc.flushMutations();
    assert.equal(FakeRO.instances[0]!.targets.size, 1);
    assert.ok(chReads > 0);
    assert.equal(sc.scrollTop, 0);

    ac.abort();
    assert.equal(FakeRO.instances[0]!.targets.size, 0);
    assert.equal(FakeMO.instances[0]!.active, false);
  });

  it('attachKeyboardScrollAnchor defers onResume sync onto rAF and cancels on re-hide or abort', () => {
    FakeMO.instances = [];
    FakeRO.instances = [];
    const doc = new FakeDoc();
    const pane = new FakeNode('imp-pane', doc);
    const sc = new FakeNode('div', doc);
    let chReads = 0;
    const ch = 600;
    Object.defineProperty(sc, 'clientHeight', { get() { chReads++; return ch; } });
    pane.append(sc);
    doc.documentElement.append(pane);

    let rafSeq = 0;
    const rafs = new Map<number, () => void>();
    const cancelled: number[] = [];
    const win = new FakeNode('window');
    Object.assign(win, {
      innerWidth: 443,
      innerHeight: 862,
      document: doc,
      visualViewport: null,
      matchMedia: () => ({ matches: true }),
      getComputedStyle: () => ({ position: 'static', getPropertyValue: () => '' }),
      requestAnimationFrame: (cb: () => void): number => {
        const id = ++rafSeq;
        rafs.set(id, cb);
        return id;
      },
      cancelAnimationFrame: (id: number): void => {
        cancelled.push(id);
        rafs.delete(id);
      },
    });
    doc.defaultView = win;

    pane.setAttribute('data-pane-inactive', 'true');
    const ac = new AbortController();
    helpers.attachKeyboardScrollAnchor(sc as unknown as HTMLElement, { signal: ac.signal });
    assert.equal(chReads, 0);
    assert.equal(rafs.size, 0);

    // 1. Reveal schedules rAF with 0 synchronous clientHeight reads; firing rAF runs sync once.
    pane.removeAttribute('data-pane-inactive');
    helpers.syncPaneContainment(pane as unknown as HTMLElement);
    doc.flushMutations();
    assert.equal(chReads, 0, 'expected 0 synchronous clientHeight reads during onResume when rAF exists');
    assert.equal(rafs.size, 1, 'expected 1 queued onResume rAF');
    assert.equal(FakeRO.instances[0]!.targets.size, 1);

    const [[id1, cb1]] = [...rafs.entries()] as [[number, () => void]];
    rafs.delete(id1);
    cb1();
    assert.ok(chReads > 0, 'expected clientHeight read when onResume rAF fires');
    assert.equal(rafs.size, 0);

    // 2. Rapid resume -> re-hide before rAF cancels pending rAF and reads 0 layout.
    pane.setAttribute('data-pane-inactive', 'true');
    helpers.syncPaneContainment(pane as unknown as HTMLElement);
    doc.flushMutations();
    chReads = 0;

    pane.removeAttribute('data-pane-inactive');
    helpers.syncPaneContainment(pane as unknown as HTMLElement);
    doc.flushMutations();
    assert.equal(chReads, 0);
    assert.equal(rafs.size, 1);
    const id2 = [...rafs.keys()][0]!;

    pane.setAttribute('data-pane-inactive', 'true');
    helpers.syncPaneContainment(pane as unknown as HTMLElement);
    doc.flushMutations();
    assert.equal(rafs.size, 0, 'expected onHide to cancel queued onResume rAF');
    assert.ok(cancelled.includes(id2), 'expected cancelAnimationFrame for re-hidden onResume rAF');
    assert.equal(chReads, 0);

    // 3. Resume -> abort before rAF cancels pending rAF and leaves 0 leaked ROs/rAFs.
    pane.removeAttribute('data-pane-inactive');
    helpers.syncPaneContainment(pane as unknown as HTMLElement);
    doc.flushMutations();
    assert.equal(chReads, 0);
    assert.equal(rafs.size, 1);
    const id3 = [...rafs.keys()][0]!;

    ac.abort();
    assert.equal(rafs.size, 0, 'expected abort/cleanup to cancel queued onResume rAF');
    assert.ok(cancelled.includes(id3), 'expected cancelAnimationFrame on abort');
    assert.equal(chReads, 0);
    assert.equal(FakeRO.instances[0]!.targets.size, 0);
    assert.equal(FakeMO.instances[0]!.active, false);
  });
});
