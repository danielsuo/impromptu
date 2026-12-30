/**
 * Pure-Node unit and static-contract tests for fast, compositor-only,
 * interruptible pane slide-in/out transitions across clients/web/core/motion.ts,
 * ui/components/{pane,split,drawer,sheet,nav_stack,scroll_helpers}, and
 * first-party Workbench/Flywheel/Diff callers + skills/specs.
 */
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const REPO_DIR = resolve(UI_DIR, '..', '..');

class FakeStyle {
  private readonly _props = new Map<string, string>();
  gridColumn = '';
  gridRow = '';
  willChange = '';
  pointerEvents = '';
  transform = '';
  transformOrigin = '';
  direction = '';
  getPropertyValue(k: string): string { return this._props.get(k) ?? ''; }
  setProperty(k: string, v: string): void { this._props.set(k, v); }
  removeProperty(k: string): string { const v = this._props.get(k) ?? ''; this._props.delete(k); return v; }
}

class FakeAnim {
  playState: AnimationPlayState = 'running';
  currentTime: number | null = 0;
  readonly keyframes: Keyframe[];
  readonly opts: KeyframeAnimationOptions;
  readonly finished: Promise<Animation>;
  private _res!: (a: Animation) => void;
  private _rej!: (e: unknown) => void;
  canceled = false;

  constructor(keyframes: Keyframe[], opts: KeyframeAnimationOptions) {
    this.keyframes = keyframes;
    this.opts = opts;
    this.finished = new Promise<Animation>((res, rej) => { this._res = res; this._rej = rej; });
    this.finished.catch(() => {});
  }

  finish(): void {
    if (this.playState !== 'running') return;
    this.playState = 'finished';
    this.currentTime = Number(this.opts.duration ?? 0);
    this._res(this as unknown as Animation);
  }

  cancel(): void {
    if (this.canceled) return;
    this.canceled = true;
    this.playState = 'idle';
    this._rej(new Error('canceled'));
  }
}

const camelToData = (k: string): string => `data-${k.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`)}`;

class FakeEl {
  readonly nodeType = 1;
  readonly tagName: string;
  readonly style = new FakeStyle();
  readonly anims: FakeAnim[] = [];
  readonly dataset: Record<string, string>;
  private readonly _attrs = new Map<string, string>();
  ownerDocument: FakeDoc;
  parentElement: FakeEl | null = null;
  firstChild: FakeEl | null = null;
  shadowHost: FakeEl | null = null;
  isConnected = true;
  hidden = false;
  inert = false;
  offsetWidth = 360;
  offsetHeight = 240;
  blurred = 0;

  getRootNode(): { host?: FakeEl } | FakeDoc {
    if (this.shadowHost) return { host: this.shadowHost };
    for (let c: FakeEl | null = this; c; c = c.parentElement) {
      if (c.shadowHost) return { host: c.shadowHost };
    }
    return this.ownerDocument;
  }

  constructor(tag: string, doc: FakeDoc) {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
    this.dataset = new Proxy<Record<string, string>>({}, {
      get: (_t, p) => (typeof p === 'string' ? this._attrs.get(camelToData(p)) : undefined),
      set: (_t, p, v) => { if (typeof p === 'string') this._attrs.set(camelToData(p), String(v)); return true; },
      deleteProperty: (_t, p) => { if (typeof p === 'string') this._attrs.delete(camelToData(p)); return true; },
    });
  }

  append(child: FakeEl): void {
    child.parentElement = this;
    child.ownerDocument = this.ownerDocument;
    if (!this.firstChild) this.firstChild = child;
  }

  contains(other: unknown): boolean {
    if (!(other instanceof FakeEl)) return false;
    for (let c: FakeEl | null = other; c; c = c.parentElement) if (c === this) return true;
    return false;
  }

  hasAttribute(k: string): boolean {
    if (k === 'hidden') return this.hidden || this._attrs.has('hidden');
    if (k === 'inert') return this.inert || this._attrs.has('inert');
    return this._attrs.has(k);
  }

  getAttribute(k: string): string | null {
    if (k === 'hidden') return this.hidden ? '' : null;
    if (k === 'inert') return this.inert ? '' : null;
    return this._attrs.get(k) ?? null;
  }

  setAttribute(k: string, v: string): void {
    this._attrs.set(k, v);
    if (k === 'hidden') this.hidden = true;
    if (k === 'inert') this.inert = true;
  }

  removeAttribute(k: string): void {
    this._attrs.delete(k);
    if (k === 'hidden') this.hidden = false;
    if (k === 'inert') this.inert = false;
  }

  closest(sel: string): FakeEl | null {
    const m = /^\[([a-z-]+)\]$/.exec(sel);
    if (!m) return null;
    for (let c: FakeEl | null = this; c; c = c.parentElement) {
      if (c.hasAttribute(m[1]!)) return c;
    }
    return null;
  }

  blur(): void {
    this.blurred++;
    if (this.ownerDocument.activeElement === this) this.ownerDocument.activeElement = null;
  }

  animate(kf: Keyframe[], opts: KeyframeAnimationOptions): Animation {
    const a = new FakeAnim(kf, opts);
    this.anims.push(a);
    return a as unknown as Animation;
  }
}

class FakeDoc {
  readonly documentElement: FakeEl;
  activeElement: FakeEl | null = null;
  prefersReduced = false;
  computedScale = '';
  computedStyleCalls = 0;
  adoptedStyleSheets: Array<{
    disabled?: boolean;
    replaceSync?: (css: string) => void;
    cssRules?: Array<{ selectorText?: string; style?: Partial<FakeStyle>; cssRules?: unknown[] }>;
  }> = [];
  direction = 'ltr';
  readonly defaultView: {
    matchMedia: (q: string) => { matches: boolean };
    getComputedStyle: (el: FakeEl) => { direction: string; getPropertyValue: (k: string) => string };
  };

  constructor() {
    this.documentElement = new FakeEl('html', this);
    this.defaultView = {
      matchMedia: (q: string) => ({ matches: q.includes('prefers-reduced-motion') && this.prefersReduced }),
      getComputedStyle: (el: FakeEl) => {
        this.computedStyleCalls++;
        return {
          direction: this.direction,
          getPropertyValue: (k: string) => el.style.getPropertyValue(k) || this.documentElement.style.getPropertyValue(k) || this.computedScale,
        };
      },
    };
  }
}

const parseTranslate = (tf: string): [number, number] => {
  const m = /translate3d\(([-\d.]+)(?:px|%)?,\s*([-\d.]+)(?:px|%)?,\s*0\)/.exec(tf);
  assert.ok(m, `expected translate3d, got ${tf}`);
  return [Number(m[1]), Number(m[2])];
};

describe('pane slide-in/out motion & component contract (unit)', () => {
  let hook: ReturnType<typeof registerHooks>;
  let hadHtml = false;
  let prevHtml: unknown;
  let motion: Record<string, unknown>;
  let helpers: Record<string, unknown>;
  let paneMod: Record<string, unknown>;

  before(async () => {
    const g = globalThis as Record<string, unknown>;
    hadHtml = 'HTMLElement' in g;
    prevHtml = g['HTMLElement'];
    g['HTMLElement'] = FakeEl;
    hook = registerHooks({
      resolve(spec, ctx, next) {
        if (spec.startsWith('.') && !extname(spec) && ctx.parentURL?.startsWith('file:')) {
          const cand = resolve(dirname(fileURLToPath(ctx.parentURL)), `${spec}.ts`);
          if (existsSync(cand)) return next(pathToFileURL(cand).href, ctx);
        }
        return next(spec, ctx);
      },
    });
    motion = (await import('../core/motion.ts')) as Record<string, unknown>;
    helpers = (await import('../components/scroll_helpers.ts')) as Record<string, unknown>;
    paneMod = (await import('../components/pane.ts')) as Record<string, unknown>;
  });

  after(() => {
    hook.deregister();
    const g = globalThis as Record<string, unknown>;
    if (hadHtml) g['HTMLElement'] = prevHtml;
    else delete g['HTMLElement'];
  });

  it('collapses getMotionScale to 0 for data-motion="none"|"reduce"|"reduced", OS reduced motion, and --imp-motion-scale: 0', () => {
    const getMotionScale = motion['getMotionScale'] as (r?: Element | null) => number;
    const doc = new FakeDoc();
    const wrap = new FakeEl('div', doc);
    const el = new FakeEl('imp-pane', doc);
    doc.documentElement.append(wrap);
    wrap.append(el);

    assert.equal(getMotionScale(el as unknown as Element), 1);
    for (const val of ['none', 'reduce', 'reduced']) {
      doc.documentElement.setAttribute('data-motion', val);
      el.style.setProperty('--imp-motion-scale', '0.8');
      assert.equal(getMotionScale(el as unknown as Element), 0, `root data-motion="${val}" must return 0`);
      doc.documentElement.removeAttribute('data-motion');
    }
    el.style.removeProperty('--imp-motion-scale');

    wrap.setAttribute('data-motion', 'none');
    assert.equal(getMotionScale(el as unknown as Element), 0, 'subtree data-motion="none" must return 0');
    wrap.removeAttribute('data-motion');

    doc.prefersReduced = true;
    assert.equal(getMotionScale(el as unknown as Element), 0, 'OS prefers-reduced-motion: reduce must return 0');
    doc.prefersReduced = false;

    doc.documentElement.style.setProperty('--imp-motion-scale', '0');
    assert.equal(getMotionScale(el as unknown as Element), 0, '--imp-motion-scale: 0 must return 0');
  });

  it('resolves getMotionScale / isReducedMotion with 0 getComputedStyle calls across inline ancestors, shadow hosts, detached elements, and adoptedStyleSheets', () => {
    const getMotionScale = motion['getMotionScale'] as (r?: Element | null) => number;
    const isReducedMotion = motion['isReducedMotion'] as (r?: Element | null) => boolean;
    const doc = new FakeDoc();
    const wrap = new FakeEl('div', doc);
    const el = new FakeEl('imp-pane', doc);
    doc.documentElement.append(wrap);
    wrap.append(el);

    // (a) Default (1), root/ancestor/element inline overrides, nearest-wins, clamping [0, 10], invalid/empty ignored.
    assert.equal(getMotionScale(el as unknown as Element), 1);
    assert.equal(isReducedMotion(el as unknown as Element), false);
    assert.equal(doc.computedStyleCalls, 0, 'default getMotionScale must not call getComputedStyle');

    doc.documentElement.style.setProperty('--imp-motion-scale', '0.5');
    assert.equal(getMotionScale(el as unknown as Element), 0.5);
    wrap.style.setProperty('--imp-motion-scale', '4');
    assert.equal(getMotionScale(el as unknown as Element), 4, 'container=4 must beat html=0.5');
    el.style.setProperty('--imp-motion-scale', '0.8');
    assert.equal(getMotionScale(el as unknown as Element), 0.8, 'el=0.8 must beat wrap=4');

    el.style.setProperty('--imp-motion-scale', '99');
    assert.equal(getMotionScale(el as unknown as Element), 10, 'upper clamp to 10');
    el.style.setProperty('--imp-motion-scale', '-3');
    assert.equal(getMotionScale(el as unknown as Element), 0, 'lower clamp to 0');
    assert.equal(isReducedMotion(el as unknown as Element), true);

    for (const bad of ['', '   ', 'auto', 'NaN', 'Infinity']) {
      el.style.setProperty('--imp-motion-scale', bad);
      assert.equal(getMotionScale(el as unknown as Element), 4, `invalid inline "${bad}" must fall through to ancestor wrap=4`);
    }
    el.style.removeProperty('--imp-motion-scale');
    wrap.style.removeProperty('--imp-motion-scale');
    doc.documentElement.style.removeProperty('--imp-motion-scale');

    // ShadowRoot host crossing: inline override on host applies to shadow child.
    const host = new FakeEl('imp-card', doc);
    doc.documentElement.append(host);
    host.style.setProperty('--imp-motion-scale', '2.5');
    const shadowInner = new FakeEl('div', doc);
    const shadowLeaf = new FakeEl('span', doc);
    shadowInner.shadowHost = host;
    shadowInner.append(shadowLeaf);
    assert.equal(getMotionScale(shadowLeaf as unknown as Element), 2.5, 'must cross ShadowRoot.host for inline scale');

    // Cross-realm / fake-DOM element (not instanceof globalThis.HTMLElement).
    const crossRealm = {
      ownerDocument: doc,
      parentElement: wrap,
      style: new FakeStyle(),
      getAttribute: () => null,
      closest: () => null,
    };
    crossRealm.style.setProperty('--imp-motion-scale', '1.5');
    assert.equal(getMotionScale(crossRealm as unknown as Element), 1.5, 'must read inline style without instanceof HTMLElement');

    // data-motion values and prefers-reduced-motion: reduce (all with 0 getComputedStyle).
    for (const val of ['none', 'reduce', 'reduced']) {
      doc.documentElement.setAttribute('data-motion', val);
      el.style.setProperty('--imp-motion-scale', '0.8');
      assert.equal(getMotionScale(el as unknown as Element), 0, `root data-motion="${val}" must override inline el=0.8`);
      assert.equal(isReducedMotion(el as unknown as Element), true);
      doc.documentElement.removeAttribute('data-motion');
    }
    el.style.removeProperty('--imp-motion-scale');

    doc.prefersReduced = true;
    assert.equal(getMotionScale(el as unknown as Element), 0);
    assert.equal(isReducedMotion(el as unknown as Element), true);

    // (b) data-motion="full" overrides prefers-reduced-motion, while html inline --imp-motion-scale: 0 still returns 0.
    doc.documentElement.setAttribute('data-motion', 'full');
    assert.equal(getMotionScale(el as unknown as Element), 1);
    doc.documentElement.style.setProperty('--imp-motion-scale', '0');
    assert.equal(getMotionScale(el as unknown as Element), 0, 'data-motion="full" + html inline 0 must return 0');
    assert.equal(isReducedMotion(el as unknown as Element), true);
    doc.prefersReduced = false;

    // (c) Detached element still falls back to documentElement inline style.
    const detached = new FakeEl('div', doc);
    detached.isConnected = false;
    doc.documentElement.style.setProperty('--imp-motion-scale', '0.4');
    assert.equal(getMotionScale(detached as unknown as Element), 0.4, 'detached element must inherit html inline scale');
    doc.documentElement.style.removeProperty('--imp-motion-scale');

    // (c) adoptedStyleSheets :root --imp-motion-scale (matching <imp-frame> applyTheme) is honored with 0 getComputedStyle.
    const makeSheet = (sel: string, val: string, disabled = false) => {
      const st = new FakeStyle();
      if (val) st.setProperty('--imp-motion-scale', val);
      return { disabled, cssRules: [{ selectorText: sel, style: st }] };
    };
    doc.adoptedStyleSheets = [makeSheet(':root', '0.5')];
    assert.equal(getMotionScale(el as unknown as Element), 0.5, 'adoptedStyleSheets :root 0.5 must be honored');
    doc.adoptedStyleSheets = [makeSheet(':root', '0')];
    assert.equal(getMotionScale(el as unknown as Element), 0, 'adoptedStyleSheets :root 0 with data-motion="full" must return 0');
    assert.equal(isReducedMotion(el as unknown as Element), true);
    // Inline override on element/ancestor beats adoptedStyleSheets :root; disabled sheet ignored; later sheet wins.
    doc.adoptedStyleSheets = [makeSheet(':root', '0.5'), makeSheet(':root', '2'), makeSheet(':root', '0', true)];
    assert.equal(getMotionScale(el as unknown as Element), 2, 'last enabled adoptedStyleSheets :root wins');
    wrap.style.setProperty('--imp-motion-scale', '3');
    assert.equal(getMotionScale(el as unknown as Element), 3, 'inline ancestor beats adoptedStyleSheets :root');
    wrap.style.removeProperty('--imp-motion-scale');
    // Unrelated lazy adopted sheets (e.g. main-shell widget sheets or conditional :root[data-foo] rules) keep default 1.
    doc.adoptedStyleSheets = [makeSheet('.lazy-widget', ''), makeSheet(":root[data-motion='reduce']", '0')];
    assert.equal(getMotionScale(el as unknown as Element), 1);
    // Minimal fake-DOM adopted sheets lacking cssRules or rule.style.getPropertyValue are skipped cleanly without throwing.
    doc.adoptedStyleSheets = [
      makeSheet(':root', '0.75'),
      { replaceSync() {} },
      { cssRules: [{ selectorText: ':root', style: {} }] },
    ];
    assert.equal(getMotionScale(el as unknown as Element), 0.75, 'sheets without cssRules/getPropertyValue must be skipped');
    doc.adoptedStyleSheets = [{ replaceSync() {} }];
    assert.equal(getMotionScale(el as unknown as Element), 1, 'cssRules-less adopted sheet alone must default to 1');

    // EC3: root data-motion="reduce"|"reduced"|"none" (tokens.css --imp-motion-scale: 0 !important) still inherits 0
    // into a subtree with data-motion="full" unless the subtree itself sets an inline --imp-motion-scale.
    doc.adoptedStyleSheets = [];
    wrap.setAttribute('data-motion', 'full');
    for (const val of ['none', 'reduce', 'reduced']) {
      doc.documentElement.setAttribute('data-motion', val);
      doc.documentElement.style.setProperty('--imp-motion-scale', '1');
      assert.equal(getMotionScale(el as unknown as Element), 0, `root data-motion="${val}" must inherit 0 into data-motion="full" subtree`);
      wrap.style.setProperty('--imp-motion-scale', '0.8');
      assert.equal(getMotionScale(el as unknown as Element), 0.8, 'subtree inline --imp-motion-scale overrides inherited root 0');
      wrap.style.removeProperty('--imp-motion-scale');
    }
    doc.documentElement.style.removeProperty('--imp-motion-scale');
    doc.documentElement.removeAttribute('data-motion');
    wrap.removeAttribute('data-motion');

    assert.equal(doc.computedStyleCalls, 0, 'getMotionScale/isReducedMotion must make 0 getComputedStyle calls');
  });

  it('runs spring().retarget() at exact durationMs (zeta=1, 0 overshoot) with exact keyframe-interpolated reversal', async () => {
    const spring = motion['spring'] as (
      init: number,
      opts: Record<string, unknown>,
    ) => {
      value: { peek(): number };
      velocity(): number;
      retarget(n: number, o?: { velocity?: number; durationMs?: number }): Promise<void>;
      stop(): void;
    };
    const enterMs = helpers['PANE_ENTER_MS'] as number;
    const exitMs = helpers['PANE_EXIT_MS'] as number;
    assert.equal(typeof enterMs, 'number', 'scroll_helpers must export PANE_ENTER_MS');
    assert.equal(typeof exitMs, 'number', 'scroll_helpers must export PANE_EXIT_MS');
    assert.ok(enterMs >= 140 && enterMs <= 180, `PANE_ENTER_MS ${enterMs} must be in [140, 180]`);
    assert.ok(exitMs >= 100 && exitMs <= 130, `PANE_EXIT_MS ${exitMs} must be in [100, 130]`);
    assert.ok(exitMs < enterMs, 'exit must be strictly faster than enter');

    const doc = new FakeDoc();
    const el = new FakeEl('div', doc);
    doc.documentElement.append(el);
    const sp = spring(400, {
      preset: 'snappy',
      root: el,
      effects: [{ element: el, transform: (v: number) => `translate3d(${Math.round(v * 100) / 100}px, 0, 0)` }],
    });

    const p1 = sp.retarget(0, { durationMs: enterMs });
    assert.equal(el.anims.length, 1);
    const a1 = el.anims[0]!;
    assert.equal(a1.opts.duration, enterMs, 'enter WAAPI duration must match durationMs without 1.5x inflation');
    for (const kf of a1.keyframes) {
      const [x] = parseTranslate(String(kf['transform']));
      assert.ok(x >= 0 && x <= 400, `critically damped enter must not overshoot [0, 400], got ${x}`);
    }

    // Reverse between two keyframes and verify <= 0.05px mismatch against WAAPI linear interpolation.
    const tMid = enterMs * (5.5 / (a1.keyframes.length - 1));
    a1.currentTime = tMid;
    const k5 = parseTranslate(String(a1.keyframes[5]!['transform']))[0];
    const k6 = parseTranslate(String(a1.keyframes[6]!['transform']))[0];
    const expectedInterp = (k5 + k6) / 2;
    const velBefore = sp.velocity();
    assert.ok(velBefore < 0, 'opening velocity must be negative');

    const p2 = sp.retarget(400, { durationMs: exitMs });
    assert.equal(a1.canceled, true);
    const a2 = el.anims[1]!;
    assert.equal(a2.opts.duration, exitMs, 'exit WAAPI duration must match durationMs');
    const startX = parseTranslate(String(a2.keyframes[0]!['transform']))[0];
    assert.ok(Math.abs(startX - expectedInterp) <= 0.05, `reversal jumped ${expectedInterp} -> ${startX}`);
    a2.finish();
    await Promise.all([p1, p2]);
    assert.equal(sp.value.peek(), 400);
    assert.equal(el.style.willChange, '');

    // Scales cleanly with --imp-motion-scale and settles synchronously under data-motion="none".
    doc.documentElement.style.setProperty('--imp-motion-scale', '0.5');
    const p3 = sp.retarget(0, { durationMs: enterMs });
    assert.equal(el.anims[2]!.opts.duration, Math.round(enterMs * 0.5));
    el.anims[2]!.finish();
    await p3;

    doc.documentElement.setAttribute('data-motion', 'none');
    const beforeCount = el.anims.length;
    await sp.retarget(400, { durationMs: exitMs });
    assert.equal(el.anims.length, beforeCount, 'data-motion="none" must spawn 0 WAAPI animations');
    assert.equal(sp.value.peek(), 400);
  });

  it('slidePane handles LTR/RTL signs, deferred exit, immediate inert/blur, mid-flight reversal, grid restore, 0ms gates & abort', async () => {
    const slidePane = paneMod['slidePane'] as (
      el: HTMLElement,
      open: boolean,
      opts?: { side?: string; sizePx?: number; instant?: boolean; signal?: AbortSignal; onSettled?: () => void },
    ) => boolean;
    const withHydrating = motion['withHydrating'] as <T>(fn: () => T) => T;
    assert.equal(typeof slidePane, 'function', 'clients/web/components/pane.ts must export slidePane');

    const cases: Array<[string, 'ltr' | 'rtl', number, number]> = [
      ['start', 'ltr', -100, 0],
      ['end', 'ltr', 100, 0],
      ['start', 'rtl', 100, 0],
      ['end', 'rtl', -100, 0],
      ['top', 'ltr', 0, -100],
      ['bottom', 'rtl', 0, 100],
    ];
    for (const [side, dir, ex, ey] of cases) {
      const doc = new FakeDoc();
      doc.documentElement.setAttribute('dir', dir);
      const el = new FakeEl('imp-pane', doc);
      doc.documentElement.append(el);
      const running = slidePane(el as unknown as HTMLElement, true, { side });
      assert.equal(running, true, `${side}/${dir} should animate enter`);
      assert.equal(el.dataset['slideState'], 'entering');
      const a = el.anims[0]!;
      assert.deepEqual(parseTranslate(String(a.keyframes[0]!['transform'])), [ex, ey], `${side}/${dir} start`);
      assert.deepEqual(parseTranslate(String(a.keyframes[a.keyframes.length - 1]!['transform'])), [0, 0], `${side}/${dir} end`);
      a.finish();
      await Promise.resolve();
      await Promise.resolve();
      assert.equal(el.dataset['slideState'], undefined);
      assert.equal(el.dataset['slideSide'], undefined, 'transient slideSide cleared on settle');
      assert.equal(el.style.willChange, '');
    }

    // Exit defers hidden, sets inert + aria-hidden + blurs focused child, saves/restores gridColumn/gridRow.
    const doc = new FakeDoc();
    const el = new FakeEl('imp-pane', doc);
    const child = new FakeEl('button', doc);
    el.append(child);
    doc.documentElement.append(el);
    el.dataset['slideSide'] = 'end';
    el.style.gridColumn = '3';
    el.style.gridRow = '1';
    doc.activeElement = child;

    let exited = 0;
    assert.equal(slidePane(el as unknown as HTMLElement, false, {
      side: 'end',
      onSettled: () => { exited++; el.hidden = true; el.dataset['paneInactive'] = 'true'; },
    }), true);
    assert.equal(exited, 0, 'onSettled deferred until exit completes');
    assert.equal(el.hidden, false);
    assert.equal(el.inert, true);
    assert.equal(el.getAttribute('aria-hidden'), 'true');
    assert.equal(child.blurred, 1);
    assert.equal(el.dataset['slideState'], 'exiting');
    assert.equal(el.style.getPropertyValue('--_slide-sz'), '360px');
    assert.equal(el.style.gridColumn, '');
    assert.equal(el.style.gridRow, '');

    // Duplicate exit in same direction does not restart animation; updates onSettled.
    const animCount = el.anims.length;
    let exited2 = 0;
    assert.equal(slidePane(el as unknown as HTMLElement, false, { side: 'end', onSettled: () => { exited2++; } }), true);
    assert.equal(el.anims.length, animCount);

    // Rapid reopen mid-exit cancels exit callback, restores grid & a11y, reverses from mid-flight.
    el.anims[0]!.currentTime = 50;
    assert.equal(slidePane(el as unknown as HTMLElement, true, { side: 'end' }), true);
    assert.equal(el.dataset['slideState'], 'entering');
    assert.equal(el.inert, false);
    assert.equal(el.getAttribute('aria-hidden'), null);
    assert.equal(el.style.gridColumn, '3');
    assert.equal(el.style.gridRow, '1');
    assert.equal(el.style.getPropertyValue('--_slide-sz'), '');
    const revStart = parseTranslate(String(el.anims[1]!.keyframes[0]!['transform']))[0];
    assert.ok(revStart > 5 && revStart < 99, `expected mid-flight reversal start, got ${revStart}`);
    el.anims[1]!.finish();
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(exited, 0);
    assert.equal(exited2, 0);
    assert.equal(el.dataset['slideSide'], 'end', 'host-declared slideSide preserved');

    // Full exit settle then reopen clears inert & aria-hidden cleanly (no paneA11y poisoning).
    assert.equal(slidePane(el as unknown as HTMLElement, false, {
      side: 'end',
      onSettled: () => { el.hidden = true; el.dataset['paneInactive'] = 'true'; },
    }), true);
    el.anims[2]!.finish();
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(el.hidden, true);
    assert.equal(el.inert, true);
    assert.equal(el.getAttribute('aria-hidden'), 'true');
    assert.equal(el.dataset['slideState'], undefined);
    assert.equal(el.style.gridColumn, '3');

    el.hidden = false;
    delete el.dataset['paneInactive'];
    assert.equal(slidePane(el as unknown as HTMLElement, true, { side: 'end', instant: true }), false);
    assert.equal(el.inert, false);
    assert.equal(el.getAttribute('aria-hidden'), null);

    // 0ms gates: withHydrating, 0px exit, data-motion="none", and minimal DOM without style/animate.
    const n0 = el.anims.length;
    assert.equal(withHydrating(() => slidePane(el as unknown as HTMLElement, true, { side: 'end' })), false);
    let zeroDone = false;
    assert.equal(slidePane(el as unknown as HTMLElement, false, { side: 'end', sizePx: 0, onSettled: () => { zeroDone = true; } }), false);
    assert.equal(zeroDone, true);
    doc.documentElement.setAttribute('data-motion', 'none');
    assert.equal(slidePane(el as unknown as HTMLElement, false, { side: 'end' }), false);
    doc.documentElement.removeAttribute('data-motion');
    assert.equal(el.anims.length, n0);

    let bareDone = false;
    const bare = { isConnected: true, dataset: {}, ownerDocument: doc } as unknown as HTMLElement;
    assert.equal(slidePane(bare, false, { side: 'end', onSettled: () => { bareDone = true; } }), false);
    assert.equal(bareDone, true);

    // Immediate reversal at currentTime=0 (already at target, 0 velocity) settles synchronously.
    assert.equal(slidePane(el as unknown as HTMLElement, true, { side: 'end' }), true);
    const ct0Enter = el.anims.at(-1)!;
    ct0Enter.currentTime = 0;
    let ct0Done = false;
    assert.equal(slidePane(el as unknown as HTMLElement, false, {
      side: 'end',
      onSettled: () => { ct0Done = true; el.hidden = true; },
    }), false);
    assert.equal(ct0Done, true);
    assert.equal(el.hidden, true);
    assert.equal(el.inert, true);
    assert.equal(el.dataset['slideState'], undefined);
    assert.equal(ct0Enter.playState, 'idle');
    el.hidden = false;
    assert.equal(slidePane(el as unknown as HTMLElement, true, { side: 'end', instant: true }), false);

    // Abort cancels in-flight slide and cleans up without running onSettled.
    const ac = new AbortController();
    let abortDone = false;
    assert.equal(slidePane(el as unknown as HTMLElement, false, { side: 'end', signal: ac.signal, onSettled: () => { abortDone = true; } }), true);
    ac.abort();
    assert.equal(abortDone, false);
    assert.equal(el.dataset['slideState'], undefined);
    assert.equal(el.style.getPropertyValue('--_slide-sz'), '');
    assert.equal(el.style.willChange, '');
  });

  it('task-965: resolves isRtl with 0 getComputedStyle calls across default LTR shell, [dir], nested overrides, inline style.direction, shadow hosts, and falls back only on dir="auto"', () => {
    const isRtl = helpers['isRtl'] as (el: HTMLElement) => boolean;
    const doc = new FakeDoc();
    const wrap = new FakeEl('div', doc);
    const el = new FakeEl('imp-pane', doc);
    doc.documentElement.append(wrap);
    wrap.append(el);

    // 1. Default LTR shell with NO dir attribute at all -> false, 0 getComputedStyle calls.
    doc.computedStyleCalls = 0;
    assert.equal(isRtl(el as unknown as HTMLElement), false);
    assert.equal(doc.computedStyleCalls, 0, 'default shell without [dir] must not call getComputedStyle');

    // 2. Root dir="ltr" and dir="rtl" -> 0 getComputedStyle calls.
    doc.documentElement.setAttribute('dir', 'ltr');
    assert.equal(isRtl(el as unknown as HTMLElement), false);
    doc.documentElement.setAttribute('dir', 'rtl');
    assert.equal(isRtl(el as unknown as HTMLElement), true);
    assert.equal(doc.computedStyleCalls, 0, 'root dir="ltr"/"rtl" must not call getComputedStyle');

    // 3. Nested subtree dir="ltr" inside root dir="rtl" (and invalid/empty dir="" skipped).
    wrap.setAttribute('dir', 'ltr');
    el.setAttribute('dir', '');
    assert.equal(isRtl(el as unknown as HTMLElement), false, 'empty dir="" must fall through to ancestor dir="ltr"');
    el.setAttribute('dir', 'invalid');
    assert.equal(isRtl(el as unknown as HTMLElement), false, 'invalid dir value must fall through to ancestor dir="ltr"');
    el.removeAttribute('dir');
    assert.equal(doc.computedStyleCalls, 0);

    // 4. Inline style.direction overrides [dir] on the same or nearer element with 0 getComputedStyle calls.
    el.style.direction = 'rtl';
    assert.equal(isRtl(el as unknown as HTMLElement), true, 'inline style.direction="rtl" must beat ancestor dir="ltr"');
    el.style.direction = 'ltr';
    wrap.setAttribute('dir', 'rtl');
    assert.equal(isRtl(el as unknown as HTMLElement), false, 'inline style.direction="ltr" must beat ancestor dir="rtl"');
    el.style.direction = '';
    wrap.style.direction = 'ltr';
    assert.equal(isRtl(el as unknown as HTMLElement), false, 'inline style.direction="ltr" on wrap must beat wrap dir="rtl"');
    wrap.style.direction = '';
    wrap.removeAttribute('dir');
    doc.documentElement.removeAttribute('dir');
    assert.equal(doc.computedStyleCalls, 0);

    // 5. ShadowRoot.host crossing: host dir="rtl" and inline style.direction apply to shadow descendant with 0 getComputedStyle calls.
    const host = new FakeEl('imp-card', doc);
    doc.documentElement.append(host);
    host.setAttribute('dir', 'rtl');
    const shRoot = new FakeEl('div', doc);
    const shLeaf = new FakeEl('span', doc);
    shRoot.shadowHost = host;
    shRoot.append(shLeaf);
    assert.equal(isRtl(shLeaf as unknown as HTMLElement), true, 'must cross ShadowRoot.host for [dir="rtl"]');
    assert.equal(doc.computedStyleCalls, 0);

    // 6. dir="auto" falls back to getComputedStyle(el).direction.
    wrap.setAttribute('dir', 'auto');
    doc.direction = 'rtl';
    assert.equal(isRtl(el as unknown as HTMLElement), true, 'dir="auto" must consult getComputedStyle(el).direction');
    assert.equal(doc.computedStyleCalls, 1);
    doc.direction = 'ltr';
    assert.equal(isRtl(el as unknown as HTMLElement), false);
    assert.equal(doc.computedStyleCalls, 2);

    // 7. Static shell HTML carries default dir="ltr" and canonical zero-CLS boot skeleton + CSP hash.
    const shellHtml = readFileSync(resolve(UI_DIR, 'dist/shell.html'), 'utf8');
    assert.match(shellHtml, /<html\b[^>]*\bdir="ltr"/, 'clients/web/dist/shell.html must set default dir="ltr"');
    const assetPackRs = readFileSync(resolve(UI_DIR, 'src/asset_pack.rs'), 'utf8');
    const extractRustConst = (name: string): string => {
      const m = new RegExp(`\\bconst\\s+${name}:\\s*&str\\s*=\\s*"((?:[^"\\\\]|\\\\[\\s\\S])*)"\\s*;`).exec(assetPackRs);
      assert.ok(m, `missing ${name} in clients/web/src/asset_pack.rs`);
      return m[1]!.replace(/\\\r?\n[ \t]*/g, '').replace(/\\"/g, '"').replace(/\\\\/g, '\\');
    };
    const skelCss = extractRustConst('SHELL_SKELETON_CSS');
    const skelHtml = extractRustConst('SHELL_SKELETON_HTML');
    assert.ok(shellHtml.includes(`<style>${skelCss}</style>`), 'clients/web/dist/shell.html must embed SHELL_SKELETON_CSS');
    assert.ok(
      shellHtml.includes(`<div id="imp-root" data-imp-shell="mvp">${skelHtml}</div>`),
      'clients/web/dist/shell.html must embed SHELL_SKELETON_HTML inside #imp-root',
    );
    const skelHash = `'sha256-${createHash('sha256').update(skelCss).digest('base64')}'`;
    assert.ok(
      shellHtml.includes(`style-src 'self' ${skelHash};`),
      `clients/web/dist/shell.html CSP must pin exact skeleton style-src hash ${skelHash}`,
    );
  });

  it('wires CSS exit hooks, deletes obsolete peek keyframes, and codifies the contract in skills & specs', () => {
    const tokens = readFileSync(resolve(UI_DIR, 'theme/tokens.css'), 'utf8');
    assert.match(tokens, /\[data-motion='none'\]/);

    const shellCss = readFileSync(resolve(REPO_DIR, 'packages/workbench/ui/shell.css'), 'utf8');
    assert.doesNotMatch(shellCss, /imp-wb-peek-enter/, 'obsolete imp-wb-peek-enter keyframes must be deleted');
    assert.match(shellCss, /\.imp-wb-page-split\s*>\s*imp-pane\[data-page-role='detail'\]\s*>\s*\.imp-wb-slot\s*>\s*\*,[\s\S]*?animation:\s*none;/);
    assert.match(shellCss, /\.imp-wb-construct\[data-slide-state='exiting'\]/);

    const diffCss = readFileSync(resolve(REPO_DIR, 'packages/diff/ui/diff.css'), 'utf8');
    assert.match(diffCss, /\.df-outline-dock:not\(\[data-slide-state='exiting'\]\)/);

    const fwCss = readFileSync(resolve(REPO_DIR, 'packages/flywheel/ui/flywheel.css'), 'utf8');
    assert.match(fwCss, /\.fw-detail-drawer\[pin='docked'\]\[data-state='exiting'\]/);

    const navCss = readFileSync(resolve(UI_DIR, 'components/nav_stack.css'), 'utf8');
    assert.match(navCss, /data-nav-state='exiting'[^}]*pointer-events:\s*none/);

    const docs = [
      'clients/web/skills/design-ui/SKILL.md',
      'clients/web/skills/design-ui/references/interactions-and-motion.md',
      'clients/web/skills/design-ui/references/components/layout-and-overlays.md',
      'specs/visual-style.md',
      'clients/web/components/README.md',
      'skills/review/SKILL.md',
    ];
    for (const rel of docs) {
      const txt = readFileSync(resolve(REPO_DIR, rel), 'utf8');
      assert.match(txt, /140[–-]180\s*ms/, `${rel} must state 140-180ms pane enter range`);
      assert.match(txt, /100[–-]130\s*ms/, `${rel} must state 100-130ms pane exit range`);
      assert.match(txt, /250\s*ms/, `${rel} must forbid > 250ms pane transitions`);
    }
  });
});
