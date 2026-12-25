/**
 * Pure-Node unit and static-contract tests for fast, compositor-only,
 * interruptible pane slide-in/out transitions across ui/core/motion.ts,
 * ui/components/{pane,split,drawer,sheet,nav_stack,scroll_helpers}, and
 * first-party Workbench/Flywheel/Diff callers + skills/specs.
 */
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const REPO_DIR = resolve(UI_DIR, '..');

class FakeStyle {
  private readonly _props = new Map<string, string>();
  gridColumn = '';
  gridRow = '';
  willChange = '';
  pointerEvents = '';
  transform = '';
  transformOrigin = '';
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
  isConnected = true;
  hidden = false;
  inert = false;
  offsetWidth = 360;
  offsetHeight = 240;
  blurred = 0;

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
  direction = 'ltr';
  readonly defaultView: {
    matchMedia: (q: string) => { matches: boolean };
    getComputedStyle: (el: FakeEl) => { direction: string; getPropertyValue: (k: string) => string };
  };

  constructor() {
    this.documentElement = new FakeEl('html', this);
    this.defaultView = {
      matchMedia: (q: string) => ({ matches: q.includes('prefers-reduced-motion') && this.prefersReduced }),
      getComputedStyle: (el: FakeEl) => ({
        direction: this.direction,
        getPropertyValue: (k: string) => el.style.getPropertyValue(k) || this.documentElement.style.getPropertyValue(k) || this.computedScale,
      }),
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
    assert.equal(typeof slidePane, 'function', 'ui/components/pane.ts must export slidePane');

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

  it('wires CSS exit hooks, deletes obsolete peek keyframes, and codifies the contract in skills & specs', () => {
    const tokens = readFileSync(resolve(UI_DIR, 'theme/tokens.css'), 'utf8');
    assert.match(tokens, /\[data-motion='none'\]/);

    const shellCss = readFileSync(resolve(REPO_DIR, 'plugins/workbench/ui/shell.css'), 'utf8');
    assert.doesNotMatch(shellCss, /imp-wb-peek-enter/, 'obsolete imp-wb-peek-enter keyframes must be deleted');
    assert.match(shellCss, /\.imp-wb-page-split\s*>\s*imp-pane\[data-page-role='detail'\]\s*>\s*\.imp-wb-slot\s*>\s*\*,[\s\S]*?animation:\s*none;/);
    assert.match(shellCss, /\.imp-wb-construct\[data-slide-state='exiting'\]/);

    const diffCss = readFileSync(resolve(REPO_DIR, 'plugins/diff/ui/diff.css'), 'utf8');
    assert.match(diffCss, /\.df-outline-dock:not\(\[data-slide-state='exiting'\]\)/);

    const fwCss = readFileSync(resolve(REPO_DIR, 'plugins/flywheel/ui/flywheel.css'), 'utf8');
    assert.match(fwCss, /\.fw-detail-drawer\[pin='docked'\]\[data-state='exiting'\]/);

    const navCss = readFileSync(resolve(UI_DIR, 'components/nav_stack.css'), 'utf8');
    assert.match(navCss, /data-nav-state='exiting'[^}]*pointer-events:\s*none/);

    const docs = [
      'ui/skills/ui-animations/SKILL.md',
      'ui/skills/create-layout/SKILL.md',
      'ui/skills/ui-widgets/SKILL.md',
      'specs/visual-style.md',
      'ui/components/README.md',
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
