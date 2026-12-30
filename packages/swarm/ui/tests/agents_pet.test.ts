// Focused unit tests for `swarm.agents_pet` quiet-motion toggle tooltip, accessible label,
// DOM preservation, command/param sync, and single-level Escape / popover-close behavior.

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_ROOT = resolve(HERE, '..');
const REPO_ROOT = resolve(SWARM_UI_ROOT, '../../..');
const UI_ROOT = resolve(REPO_ROOT, 'clients', 'web');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@imp/core/')) {
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'core', specifier.slice('@imp/core/'.length).replace(/\.js$/, '.ts'))).href, context);
    }
    if (specifier === '@imp/theme' || specifier === '@imp/theme/index.js') {
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'components', specifier.slice('@imp/components/'.length).replace(/\.js$/, '.ts'))).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const baseDir = dirname(fileURLToPath(context.parentURL));
      const cand = specifier.endsWith('.js')
        ? resolve(baseDir, specifier.replace(/\.js$/, '.ts'))
        : (!extname(specifier) ? resolve(baseDir, `${specifier}.ts`) : '');
      if (cand && existsSync(cand)) return nextResolve(pathToFileURL(cand).href, context);
    }
    return nextResolve(specifier, context);
  },
});

if (!('HTMLElement' in globalThis)) {
  Object.assign(globalThis, { HTMLElement: class {} });
}

import type { CommandSpec } from '../../../../clients/web/core/dispatch.ts';
import type { JsonObject } from '../../../../clients/web/core/drivable.ts';
import type { WidgetContext } from '../../../../clients/web/core/widgets.ts';

const { signal } = await import('../../../../clients/web/core/reactive.ts');
const { createSwarmAgentsPetFactory } = await import('../agents_pet.ts');

const LABEL_OFF = 'Quiet motion: pause companion animation (does not pause agents)';
const LABEL_ON = 'Quiet motion on: resume companion animation (does not pause agents)';

interface FakeEvent {
  target: FakeEl;
  key?: string;
  pointerType?: string;
  defaultPrevented: boolean;
  propagationStopped: boolean;
  preventDefault(): void;
  stopPropagation(): void;
}

type Listener = (ev: FakeEvent) => void;

class FakeEl {
  readonly tagName: string;
  readonly ownerDocument: FakeDoc;
  readonly dataset: Record<string, string> = {};
  readonly children: FakeEl[] = [];
  parentElement: FakeEl | null = null;
  className = '';
  textContent = '';
  hidden = false;
  type = '';
  variant = '';
  size = '';
  tone = '';
  iconOnly = false;
  trigger = '';
  placement = '';
  selection = '';
  chord = '';
  anchor: unknown = null;
  open = false;
  showCalls = 0;
  hideCalls = 0;
  focusCalls = 0;
  textWrites = 0;
  attrWrites: Array<[string, string]> = [];
  private _text = '';
  private readonly _attrs = new Map<string, string>();
  private readonly _listeners = new Map<string, Set<Listener>>();

  constructor(tag: string, doc: FakeDoc) {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
  }

  get text(): string {
    return this._text;
  }

  set text(v: string) {
    this.textWrites += 1;
    this._text = v;
  }

  getAttribute(name: string): string | null {
    return this._attrs.get(name) ?? null;
  }

  setAttribute(name: string, value: string): void {
    this.attrWrites.push([name, value]);
    this._attrs.set(name, value);
  }

  removeAttribute(name: string): void {
    this._attrs.delete(name);
  }

  hasAttribute(name: string): boolean {
    return this._attrs.has(name);
  }

  appendChild(child: FakeEl): FakeEl {
    if (child.parentElement) {
      const idx = child.parentElement.children.indexOf(child);
      if (idx >= 0) child.parentElement.children.splice(idx, 1);
    }
    child.parentElement = this;
    this.children.push(child);
    return child;
  }

  append(...nodes: FakeEl[]): void {
    for (const n of nodes) this.appendChild(n);
  }

  replaceChildren(...nodes: FakeEl[]): void {
    for (const c of this.children) c.parentElement = null;
    this.children.length = 0;
    this.append(...nodes);
  }

  addEventListener(type: string, fn: Listener, opts?: { signal?: AbortSignal }): void {
    if (opts?.signal?.aborted) return;
    let set = this._listeners.get(type);
    if (!set) {
      set = new Set();
      this._listeners.set(type, set);
    }
    set.add(fn);
    opts?.signal?.addEventListener('abort', () => { set.delete(fn); }, { once: true });
  }

  emit(type: string, init: { target?: FakeEl; key?: string; pointerType?: string; defaultPrevented?: boolean } = {}): FakeEvent {
    const ev: FakeEvent = {
      target: init.target ?? this,
      ...(init.key !== undefined ? { key: init.key } : {}),
      ...(init.pointerType !== undefined ? { pointerType: init.pointerType } : {}),
      defaultPrevented: Boolean(init.defaultPrevented),
      propagationStopped: false,
      preventDefault() { this.defaultPrevented = true; },
      stopPropagation() { this.propagationStopped = true; },
    };
    for (const fn of [...(this._listeners.get(type) ?? [])]) fn(ev);
    return ev;
  }

  show(): void {
    this.showCalls += 1;
    this.open = true;
  }

  hide(): void {
    this.hideCalls += 1;
    this.open = false;
  }

  focus(): void {
    this.focusCalls += 1;
  }

  closestTag(tag: string): FakeEl | null {
    const upper = tag.toUpperCase();
    for (let cur: FakeEl | null = this; cur; cur = cur.parentElement) {
      if (cur.tagName === upper) return cur;
    }
    return null;
  }

  findAll(pred: (el: FakeEl) => boolean, out: FakeEl[] = []): FakeEl[] {
    for (const c of this.children) {
      if (pred(c)) out.push(c);
      c.findAll(pred, out);
    }
    return out;
  }

  find(pred: (el: FakeEl) => boolean): FakeEl | undefined {
    return this.findAll(pred)[0];
  }
}

class FakeDoc {
  readonly defaultView = null;
  readonly documentElement: FakeEl;

  constructor() {
    this.documentElement = new FakeEl('html', this);
  }

  createElement(tag: string): FakeEl {
    return new FakeEl(tag, this);
  }

  createElementNS(_ns: string, tag: string): FakeEl {
    return new FakeEl(tag, this);
  }
}

interface CommandOutcome {
  value: { quiet?: boolean; open?: boolean };
  undo?: () => void;
  redo?: () => void;
}

function mountPet(opts: { motion?: string; initialParams?: JsonObject; initialQuiet?: boolean } = {}) {
  const doc = new FakeDoc();
  if (opts.motion) doc.documentElement.dataset['motion'] = opts.motion;
  const root = doc.createElement('div');
  const ac = new AbortController();
  const persisted = new Map<string, ReturnType<typeof signal<unknown>>>();
  if (opts.initialQuiet !== undefined) {
    persisted.set('swarm.pet.quiet', signal<unknown>(opts.initialQuiet));
  }
  let curParams: JsonObject = opts.initialParams ?? {};
  const paramSubs = new Set<(next: JsonObject) => void>();
  const commands = new Map<string, CommandSpec>();
  const dispatches: Array<{ id: string; args: Record<string, unknown> }> = [];

  const runCmd = (id: string, args: Record<string, unknown> = {}): unknown => {
    dispatches.push({ id, args });
    const spec = commands.get(id);
    assert.ok(spec, `expected registered command ${id}`);
    return spec.run(args as never, {} as never);
  };

  const ctx = {
    signal: ac.signal,
    owner: undefined,
    params: {
      get value() { return curParams; },
      subscribe(fn: (next: JsonObject) => void) {
        paramSubs.add(fn);
        return () => { paramSubs.delete(fn); };
      },
    },
    state: {
      local<T>(_scope: string, key: string, init: T) {
        let s = persisted.get(key);
        if (!s) {
          s = signal<unknown>(init);
          persisted.set(key, s);
        }
        return s;
      },
    },
    registerCommand(spec: CommandSpec) {
      commands.set(spec.id, spec);
      return () => { commands.delete(spec.id); };
    },
    dispatch: async (id: string, args?: Record<string, unknown>) => runCmd(id, args ?? {}),
  } as unknown as WidgetContext;

  const factory = createSwarmAgentsPetFactory({ now: () => 10_000, tickMs: 0 });
  factory(root as unknown as HTMLElement, ctx);

  const setParams = (next: JsonObject): void => {
    curParams = next;
    for (const fn of [...paramSubs]) fn(next);
  };

  return {
    root,
    ac,
    persisted,
    dispatches,
    runCmd,
    setParams,
  };
}

describe('swarm.agents_pet quiet-motion tooltip & accessibility', () => {
  it('mounts a popover-scoped state-aware tooltip outside the header and preserves DOM across toggles', () => {
    const { root, ac, persisted, dispatches, runCmd, setParams } = mountPet();
    try {
      const host = root.children[0];
      assert.ok(host);
      const petBtn = host.find((e) => e.className === 'swarm-agents-pet-btn');
      const popover = host.find((e) => e.className === 'swarm-agents-pet-popover');
      const popHead = host.find((e) => e.className === 'swarm-pet-pop-head');
      const spriteBtn = host.find((e) => e.className === 'swarm-pet-pop-sprite');
      const headline = host.find((e) => e.className === 'swarm-pet-pop-headline');
      const quietBtn = host.find((e) => e.className === 'swarm-pet-quiet-btn');
      assert.ok(petBtn && popover && popHead && spriteBtn && headline && quietBtn);
      const moonIcon = quietBtn.find((e) => e.tagName === 'IMP-ICON');
      assert.ok(moonIcon);
      assert.equal(moonIcon.getAttribute('name'), 'moon');

      // Outer trigger tooltip stays first on host; quiet tooltip lives inside imp-popover (not popHead)
      // so expanded-rail tooltip suppression skips it and header children stay unchanged.
      const allTips = host.findAll((e) => e.tagName === 'IMP-TOOLTIP');
      assert.equal(allTips.length, 2);
      assert.equal(allTips[0]?.anchor, petBtn);
      assert.equal(allTips[0]?.closestTag('imp-popover'), null);

      const popTips = popover.findAll((e) => e.tagName === 'IMP-TOOLTIP');
      assert.equal(popTips.length, 1);
      const quietTip = popTips[0]!;
      assert.equal(quietTip.anchor, quietBtn);
      assert.equal(quietTip.placement, 'top-end');
      assert.equal(quietTip.closestTag('imp-popover'), popover);
      assert.deepEqual(popHead.children, [spriteBtn, headline, quietBtn]);

      assert.equal(quietBtn.dataset['action'], 'toggle-quiet');
      assert.equal(quietBtn.getAttribute('title'), null, 'avoids duplicate native title tooltip');
      assert.equal(quietBtn.getAttribute('aria-pressed'), 'false');
      assert.equal(quietBtn.getAttribute('aria-label'), LABEL_OFF);
      assert.equal(quietTip.text, LABEL_OFF);
      assert.equal(petBtn.dataset['quiet'], 'false');

      // Unrelated re-evaluation writes zero redundant attributes or tooltip text updates.
      quietBtn.attrWrites.length = 0;
      quietTip.textWrites = 0;
      setParams({ now: 12_000 });
      assert.deepEqual(quietBtn.attrWrites, []);
      assert.equal(quietTip.textWrites, 0);

      // Activating <imp-button> via imp-action dispatches swarm.agents_pet.quiet once and preserves DOM nodes.
      quietBtn.emit('imp-action');
      assert.deepEqual(dispatches, [{ id: 'swarm.agents_pet.quiet', args: {} }]);
      assert.equal(persisted.get('swarm.pet.quiet')?.peek(), true);
      assert.equal(petBtn.dataset['quiet'], 'true');
      assert.equal(spriteBtn.dataset['quiet'], 'true');
      assert.equal(quietBtn.getAttribute('aria-pressed'), 'true');
      assert.equal(quietBtn.getAttribute('aria-label'), LABEL_ON);
      assert.equal(quietTip.text, LABEL_ON);
      assert.equal(host.find((e) => e.className === 'swarm-pet-pop-head'), popHead);
      assert.equal(host.find((e) => e.className === 'swarm-pet-quiet-btn'), quietBtn);
      assert.equal(quietBtn.find((e) => e.tagName === 'IMP-ICON'), moonIcon);
      assert.deepEqual(popover.findAll((e) => e.tagName === 'IMP-TOOLTIP'), [quietTip]);

      // Explicit command args + undo/redo stay synced.
      const res = runCmd('swarm.agents_pet.quiet', { quiet: false }) as CommandOutcome;
      assert.deepEqual(res.value, { quiet: false });
      assert.equal(quietBtn.getAttribute('aria-pressed'), 'false');
      assert.equal(quietBtn.getAttribute('aria-label'), LABEL_OFF);
      assert.equal(quietTip.text, LABEL_OFF);
      res.undo?.();
      assert.equal(quietBtn.getAttribute('aria-pressed'), 'true');
      assert.equal(quietBtn.getAttribute('aria-label'), LABEL_ON);
      assert.equal(quietTip.text, LABEL_ON);
      res.redo?.();
      assert.equal(quietBtn.getAttribute('aria-pressed'), 'false');
      assert.equal(quietBtn.getAttribute('aria-label'), LABEL_OFF);
      assert.equal(quietTip.text, LABEL_OFF);

      // Explicit params.quiet override controls aria-pressed, aria-label, and tooltip copy together.
      setParams({ quiet: true });
      assert.equal(quietBtn.getAttribute('aria-pressed'), 'true');
      assert.equal(quietBtn.getAttribute('aria-label'), LABEL_ON);
      assert.equal(quietTip.text, LABEL_ON);
      setParams({});
      assert.equal(quietBtn.getAttribute('aria-pressed'), 'false');
      assert.equal(quietBtn.getAttribute('aria-label'), LABEL_OFF);
      assert.equal(quietTip.text, LABEL_OFF);
    } finally {
      ac.abort();
    }
  });

  it('keeps label and aria-pressed aligned with quietSetting under reduced motion', () => {
    const { root, ac } = mountPet({ motion: 'reduce', initialQuiet: false });
    try {
      const petBtn = root.find((e) => e.className === 'swarm-agents-pet-btn')!;
      const popover = root.find((e) => e.className === 'swarm-agents-pet-popover')!;
      const quietBtn = root.find((e) => e.className === 'swarm-pet-quiet-btn')!;
      const quietTip = popover.find((e) => e.tagName === 'IMP-TOOLTIP')!;
      assert.ok(quietTip);
      assert.equal(petBtn.dataset['quiet'], 'true', 'reduced motion still freezes pose');
      assert.equal(quietBtn.getAttribute('aria-pressed'), 'false');
      assert.equal(quietBtn.getAttribute('aria-label'), LABEL_OFF);
      assert.equal(quietTip.text, LABEL_OFF);

      quietBtn.emit('imp-action');
      assert.equal(petBtn.dataset['quiet'], 'true');
      assert.equal(quietBtn.getAttribute('aria-pressed'), 'true');
      assert.equal(quietBtn.getAttribute('aria-label'), LABEL_ON);
      assert.equal(quietTip.text, LABEL_ON);
    } finally {
      ac.abort();
    }
  });

  it('dismisses the quiet tooltip before the parent popover on Escape and hides it whenever the popover closes', () => {
    const { root, ac, runCmd } = mountPet();
    try {
      const petBtn = root.find((e) => e.className === 'swarm-agents-pet-btn')!;
      const popover = root.find((e) => e.className === 'swarm-agents-pet-popover')!;
      const quietTip = popover.find((e) => e.tagName === 'IMP-TOOLTIP')!;
      assert.ok(quietTip);

      // Single-level Escape on popover (plus ignoring already-prevented Escape).
      runCmd('swarm.agents_pet.popover', { open: true });
      quietTip.show();
      popover.emit('keydown', { key: 'Escape', defaultPrevented: true });
      assert.equal(quietTip.open, true);
      assert.equal(popover.open, true);

      const firstEsc = popover.emit('keydown', { key: 'Escape' });
      assert.equal(firstEsc.defaultPrevented, true);
      assert.equal(firstEsc.propagationStopped, true);
      assert.equal(quietTip.open, false);
      assert.equal(popover.open, true);
      assert.equal(petBtn.focusCalls, 0);

      const secondEsc = popover.emit('keydown', { key: 'Escape' });
      assert.equal(secondEsc.defaultPrevented, true);
      assert.equal(popover.open, false);
      assert.equal(petBtn.getAttribute('aria-expanded'), 'false');
      assert.equal(petBtn.focusCalls, 1);

      // Single-level Escape on trigger button.
      runCmd('swarm.agents_pet.popover', { open: true });
      quietTip.show();
      petBtn.emit('keydown', { key: 'Escape' });
      assert.equal(quietTip.open, false);
      assert.equal(popover.open, true);
      petBtn.emit('keydown', { key: 'Escape' });
      assert.equal(popover.open, false);

      // Closing popover via command, imp-close, or popover-targeted imp-open-change calls quietTip.hide()
      // (even when closed, cancelling any pending cold-open timer); bubbled tooltip events are ignored.
      runCmd('swarm.agents_pet.popover', { open: true });
      const hidesBeforeCmd = quietTip.hideCalls;
      runCmd('swarm.agents_pet.popover', { open: false });
      assert.equal(quietTip.hideCalls, hidesBeforeCmd + 1);

      const hidesBeforeBubble = quietTip.hideCalls;
      popover.emit('imp-open-change', { target: quietTip });
      popover.emit('imp-close', { target: quietTip });
      assert.equal(quietTip.hideCalls, hidesBeforeBubble);

      quietTip.show();
      popover.emit('imp-open-change', { target: popover });
      assert.equal(quietTip.open, false);

      quietTip.show();
      petBtn.setAttribute('aria-expanded', 'true');
      popover.emit('imp-close', { target: popover });
      assert.equal(quietTip.open, false);
      assert.equal(petBtn.getAttribute('aria-expanded'), 'false');
    } finally {
      ac.abort();
    }
  });
});
