/**
 * Deterministic unit, security-boundary, and static-purity suite for all 5 M1b headless core modules:
 * `ui/core/{doors,focus,key,dispatch,drivable}.ts` (paired with live headless Chrome CDP tests in
 * `clients/web/tests/m1b_core_cdp.test.ts`).
 */

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { performance } from 'node:perf_hooks';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  HUMAN_ACTIVE_WINDOW_MS,
  MAX_SCHEMA_DEPTH,
  createDispatcher,
  mintClientOpId,
  validateJsonSchema,
} from '../core/dist/dispatch.js';
import {
  DoorError,
  FIRST_PARTY_MANIFEST,
  HUMAN_UNDO_LIMIT,
  can,
  canRead,
  canWrite,
  clampTaintedManifest,
  createConfirmSeal,
  createUndoStack,
  isConfirmSealed,
  requestConfirm,
  sealConfirmHandler,
} from '../core/dist/doors.js';
import {
  MAX_STATE_BYTES,
  createDrivableRegistry,
} from '../core/dist/drivable.js';
import {
  FOCUS_LAYERS,
  getResponderChain,
  pushFocusScope,
  resetFocusState,
  setAnchorOwner,
} from '../core/dist/focus.js';
import {
  HYDRA_COALESCE_MS,
  KEYMAP_PRESET_IDS,
  RESIZE_HYDRA,
  canonicalizeChord,
  compileWhen,
  createKeyEngine,
  eventToStroke,
  formatChord,
  getPresetBindings,
  validateBindings,
  whenMayOverlap,
} from '../core/dist/key.js';

import type { CapabilityManifest, CommandSource, ConfirmIntent } from '../core/doors.ts';
import type { DispatchLifecycleEvent } from '../core/dispatch.ts';
import type { KeyDispatchRequest, KeyPlatform } from '../core/key.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const M1B_MODULES = ['doors', 'focus', 'key', 'dispatch', 'drivable'] as const;

interface FakeKeyInit {
  key: string;
  code?: string;
  ctrlKey?: boolean;
  metaKey?: boolean;
  altKey?: boolean;
  shiftKey?: boolean;
  isComposing?: boolean;
  keyCode?: number;
  altGraph?: boolean;
  target?: unknown;
}

function fakeKeyEvent(init: FakeKeyInit): KeyboardEvent & { prevented: boolean; stopped: boolean } {
  const ev = {
    type: 'keydown',
    key: init.key,
    code: init.code ?? '',
    ctrlKey: init.ctrlKey ?? false,
    metaKey: init.metaKey ?? false,
    altKey: init.altKey ?? false,
    shiftKey: init.shiftKey ?? false,
    isComposing: init.isComposing ?? false,
    keyCode: init.keyCode ?? 0,
    defaultPrevented: false,
    prevented: false,
    stopped: false,
    target: init.target ?? null,
    getModifierState: (m: string): boolean => m === 'AltGraph' && Boolean(init.altGraph),
    preventDefault(): void {
      this.defaultPrevented = true;
      this.prevented = true;
    },
    stopPropagation(): void {
      this.stopped = true;
    },
    stopImmediatePropagation(): void {
      this.stopped = true;
    },
  };
  return ev as unknown as KeyboardEvent & { prevented: boolean; stopped: boolean };
}

function fakeElement(attrs: Record<string, string> = {}, parent: Element | null = null): HTMLElement {
  const map = new Map(Object.entries(attrs));
  const el = {
    tagName: 'DIV',
    nodeType: 1,
    isConnected: true,
    parentElement: parent,
    ownerDocument: null as unknown as Document,
    inert: false,
    textContent: attrs['aria-label'] ?? '',
    getAttribute: (k: string): string | null => map.get(k) ?? null,
    hasAttribute: (k: string): boolean => map.has(k),
    setAttribute: (k: string, v: string): void => { map.set(k, v); },
    removeAttribute: (k: string): void => { map.delete(k); },
    contains(other: unknown): boolean {
      for (let cur = other as { parentElement?: unknown } | null; cur; cur = (cur.parentElement as { parentElement?: unknown } | null) ?? null) {
        if (cur === el) return true;
      }
      return false;
    },
  };
  return el as unknown as HTMLElement;
}

describe('M1b static boundary & legacy sdk/doors compat', () => {
  it('enforces zero 3P/domain/components/<imp-*> leaks, zero any/eval, and acyclic DAG', () => {
    const order = new Map<string, number>(['reactive', 'floating', ...M1B_MODULES].map((m, i) => [m, i]));
    for (const mod of M1B_MODULES) {
      const src = readFileSync(resolve(UI_DIR, 'core', `${mod}.ts`), 'utf8');
      const idx = order.get(mod)!;
      for (const m of src.matchAll(/^\s*(?:import|export)\s[\s\S]*?\sfrom\s+['"]([^'"]+)['"]/gm)) {
        const spec = m[1]!;
        assert.ok(spec.startsWith('./'), `${mod}.ts must only import sibling ./core modules, found ${spec}`);
        const dep = spec.slice(2).replace(/\.(?:ts|js)$/, '');
        const depIdx = order.get(dep);
        assert.ok(depIdx !== undefined && depIdx < idx, `${mod}.ts -> ${dep} violates acyclic M1b DAG`);
      }
      assert.equal(/<imp-[a-z-]+/i.test(src), false, `${mod}.ts leaked <imp-*> tag`);
      assert.equal(/\b(?:any)\b/.test(src.replace(/\/\/[^\n]*/g, '')), false, `${mod}.ts used forbidden any`);
      assert.equal(/(?<!\.)\beval\s*\((?!get:)|\bnew\s+Function\s*\(/.test(src), false, `${mod}.ts used forbidden dynamic eval`);
      assert.equal(/\b(?:swarm|slack|observatory|kanban|notebook|notion)\b/i.test(src), false, `${mod}.ts leaked domain symbol`);
    }
    assert.deepEqual(FOCUS_LAYERS, ['base', 'pane', 'float', 'popover', 'drawer', 'modal', 'confirm']);
    resetFocusState();
  });

  it('keeps clients/web/core/doors.ts pure without legacy ui/sdk/doors.ts globals', async () => {
    const coreDoors = await import('../core/dist/doors.js') as Record<string, unknown>;
    assert.equal('TwoWay' in coreDoors, false);
    assert.equal('OneWay' in coreDoors, false);
    assert.equal('confirmOneWay' in coreDoors, false);
    assert.equal(existsSync(resolve(UI_DIR, 'sdk', 'doors.ts')), false);
  });

  it('setAnchorOwner mints collision-free IDs and keeps portaled overlays non-inert inside modal drawers (task-135)', () => {
    resetFocusState();
    const nodes: HTMLElement[] = [];
    const doc = {
      body: null as unknown as HTMLElement,
      documentElement: null as unknown as HTMLElement,
      activeElement: null as HTMLElement | null,
      defaultView: null,
      getElementById: (id: string) => nodes.find((n) => n.isConnected && n.id === id) ?? null,
      addEventListener: () => {},
      removeEventListener: () => {},
      querySelector: () => null,
      querySelectorAll: () => [],
    } as unknown as Document;
    const mk = (parent: HTMLElement | null, id = ''): HTMLElement => {
      const attrs = new Map<string, string>();
      const children: HTMLElement[] = [];
      const el = {
        tagName: 'DIV',
        nodeType: 1,
        isConnected: true,
        id,
        inert: false,
        hidden: false,
        tabIndex: 0,
        parentElement: parent,
        children,
        ownerDocument: doc,
        getAttribute: (k: string) => (k === 'id' ? el.id || null : attrs.get(k) ?? null),
        setAttribute: (k: string, v: string) => { if (k === 'id') el.id = v; else attrs.set(k, v); },
        removeAttribute: (k: string) => { if (k === 'id') el.id = ''; else attrs.delete(k); },
        hasAttribute: (k: string) => (k === 'id' ? Boolean(el.id) : attrs.has(k)),
        contains: (other: Node | null): boolean => {
          for (let c = other as HTMLElement | null; c; c = c.parentElement) if (c === (el as unknown as HTMLElement)) return true;
          return false;
        },
        querySelectorAll: () => [],
        closest: () => null,
        getBoundingClientRect: () => ({ left: 0, top: 0, right: 0, bottom: 0, width: 0, height: 0 }),
        scrollIntoView: () => {},
        focus: () => { (doc as { activeElement: HTMLElement | null }).activeElement = el as unknown as HTMLElement; },
        blur: () => {},
      };
      const typed = el as unknown as HTMLElement;
      if (parent) (parent.children as unknown as HTMLElement[]).push(typed);
      nodes.push(typed);
      return typed;
    };
    const html = mk(null);
    const body = mk(html);
    (doc as { documentElement: HTMLElement; body: HTMLElement }).documentElement = html;
    (doc as { documentElement: HTMLElement; body: HTMLElement }).body = body;

    const shell = mk(body);
    const probe = mk(shell);
    const menu = mk(body);
    setAnchorOwner(menu, probe);
    const cur = Number(probe.id.replace('imp-anc-', ''));
    assert.ok(Number.isInteger(cur) && cur >= 1, `unexpected generated anchor id: ${probe.id}`);
    const taken1 = mk(shell, `imp-anc-${cur + 1}`);
    const taken2 = mk(shell, `imp-anc-${cur + 2}`);
    const outsideDup = mk(shell, 'shared-anc');
    const drawer = mk(body);
    const btnA = mk(drawer);
    const btnB = mk(drawer);
    const btnDup = mk(drawer, 'shared-anc');

    // Skips pre-existing IDs and never collides across consecutive calls.
    setAnchorOwner(menu, btnA);
    assert.ok(btnA.id && btnA.id !== taken1.id && btnA.id !== taken2.id);
    assert.equal(menu.getAttribute('data-anchor-owner'), btnA.id);
    setAnchorOwner(menu, btnB);
    assert.notEqual(btnB.id, btnA.id);
    assert.equal(doc.getElementById(btnB.id), btnB);

    // Even when an earlier DOM sibling shares the same ID, direct ownership keeps the menu inside the modal drawer.
    const drwAc = new AbortController();
    const menuAc = new AbortController();
    try {
      pushFocusScope(drawer, { layer: 'drawer', trap: true, modal: true, signal: drwAc.signal });
      assert.equal(shell.inert, true);
      assert.equal(menu.inert, true);

      setAnchorOwner(menu, btnDup);
      assert.equal(doc.getElementById('shared-anc'), outsideDup);
      assert.deepEqual(getResponderChain(menu).slice(0, 3), [menu, btnDup, drawer]);
      pushFocusScope(menu, { layer: 'popover', trap: false, modal: false, signal: menuAc.signal });
      assert.equal(menu.inert, false, 'portaled menu anchored inside modal drawer stays interactive');
      assert.equal(shell.inert, true);

      // Re-anchoring while open re-syncs inertness immediately; manual attribute override/clear still works.
      setAnchorOwner(menu, outsideDup);
      assert.equal(menu.inert, true);
      setAnchorOwner(menu, btnA);
      assert.equal(menu.inert, false);
      menu.setAttribute('data-anchor-owner', taken1.id);
      assert.equal(getResponderChain(menu)[1], taken1);
      setAnchorOwner(menu, null);
      assert.equal(menu.getAttribute('data-anchor-owner'), null);
      assert.equal(getResponderChain(menu)[1], body);
      assert.equal(menu.inert, true);
    } finally {
      menuAc.abort();
      drwAc.abort();
      resetFocusState();
    }
  });
});

describe('clients/web/core/key.ts — presets, validator, WhenExpr, IME/intl, chords, hydra & WCAG', () => {
  it('validates all 4 presets across mac and Win/Linux with exact 0 conflicts', () => {
    assert.deepEqual(KEYMAP_PRESET_IDS, ['minimal', 'standard', 'vim', 'emacs']);
    for (const preset of KEYMAP_PRESET_IDS) {
      const bindings = getPresetBindings(preset);
      for (const platform of ['mac', 'other'] as readonly KeyPlatform[]) {
        const conflicts = validateBindings(bindings, { platforms: [platform] });
        assert.deepEqual(conflicts, [], `${preset} on ${platform} had conflicts: ${JSON.stringify(conflicts)}`);
      }
      const both = validateBindings(bindings);
      assert.deepEqual(both, [], `${preset} combined validation had conflicts`);
    }
  });

  it('enforces exact preset contracts: minimal 3+9+1, standard 0 Space leader, vim coexistence, emacs Cut guard', () => {
    const viewSlotWhen = "!focus.capture && !(focus.layer in ['modal', 'confirm'])";
    const min = getPresetBindings('minimal');
    assert.equal(min.length, 13);
    assert.deepEqual(
      min.map((b) => [b.chord, b.command, b.when ?? '', b.args?.['slot'] ?? null]),
      [
        ['Mod+Shift+p', 'omnibox.focus', '', null],
        ['Mod+p', 'omnibox.focus', '', null],
        ['Mod+Shift+f', 'ui.report_issue', '', null],
        ...[1, 2, 3, 4, 5, 6, 7, 8, 9].map((slot) => [`Mod+${slot}`, 'layout.switch_view', viewSlotWhen, slot]),
        ['Mod+Period', 'agent.stop_driving', 'agent.driving', null],
      ],
    );

    const std = getPresetBindings('standard');
    assert.equal(std.some((b) => b.chord.startsWith('Space')), false, 'standard must have 0 Space leader bindings');
    const stdMap = new Map(std.map((b) => [b.chord, b]));
    assert.equal(stdMap.get('Mod+k Mod+k')?.command, 'omnibox.focus');
    assert.equal(stdMap.get('Mod+z')?.when, '!focus.editable');
    assert.equal(stdMap.get('Mod+Shift+z')?.when, '!focus.editable');
    assert.equal(stdMap.get('Mod+k r')?.command, 'layout.resize_mode');
    for (let i = 1; i <= 9; i++) assert.equal(stdMap.get(`g ${i}`)?.command, 'layout.switch_view');
    assert.equal(stdMap.get('g i')?.command, 'focus.primary_input');
    assert.equal(stdMap.get('?')?.command, 'key.show_help');

    const vim = getPresetBindings('vim');
    assert.equal(vim.filter((b) => b.chord.startsWith('Space w ')).length, 12);
    assert.ok(vim.some((b) => b.chord === 'g g'));
    // Coexists cleanly with plugin `g <letter>` chords.
    const withPlugin = [
      ...vim,
      { chord: 'g a', command: 'view.open', layer: 'plugin' as const, when: '!focus.editable && !focus.capture && !focus.activatable && !focus.composite && !overlay.open' },
    ];
    assert.deepEqual(validateBindings(withPlugin), []);

    const emacs = getPresetBindings('emacs');
    const cx = emacs.filter((b) => b.chord.startsWith('Ctrl+x'));
    assert.equal(cx.length, 7);
    for (const b of cx) {
      assert.equal(b.when, '!focus.editable && !focus.capture && !text.selected');
    }
    assert.equal(emacs.some((b) => b.chord.startsWith('Ctrl+w')), false);
  });

  it('rejects E_SACRED_SHORTCUT (incl. plugin Ctrl+x spoofing), E_PREFIX_SHADOW, E_DUPLICATE_CHORD, and E_BARE_ONE_WAY', () => {
    const sacred = [
      'Mod+c', 'Mod+x', 'Mod+v', 'Mod+a', 'Mod+w', 'Mod+t', 'Mod+n', 'Mod+r', 'Mod+l', 'Mod+q',
      'Mod+h', 'Mod+m', 'Mod++', 'Mod+=', 'Mod+-', 'Mod+0', 'Mod+Tab',
      'Mod+Shift+t', 'Mod+Shift+n', 'Mod+Shift+r', 'Mod+Shift+i', 'Mod+Shift+j', 'Mod+Shift+c', 'Mod+Shift+Escape',
      'Ctrl+w', 'Ctrl+t', 'Ctrl+n', 'Ctrl+Tab', 'Ctrl+Shift+Tab', 'Ctrl+PageUp', 'Ctrl+PageDown',
      'Alt+Tab', 'Alt+F4', 'Alt+ArrowLeft', 'Alt+ArrowRight', 'Alt+Space', 'Alt+Escape',
      'F5', 'F11', 'F12', 'Tab', 'Shift+Tab',
      'Mod+w x', // sacred first stroke blocks multi-stroke prefixes too
      'Mod+x 2', // sacred Cut prefix on both mac and Win/Linux
      'Mod+z', 'Mod+Shift+z', // unguarded undo/redo rejected on BOTH mac and Win/Linux
    ];
    for (const chord of sacred) {
      for (const platform of ['mac', 'other'] as readonly KeyPlatform[]) {
        const res = validateBindings([{ chord, command: 'test.cmd', layer: 'plugin' }], { platforms: [platform] });
        assert.equal(res[0]?.code, 'E_SACRED_SHORTCUT', `expected E_SACRED_SHORTCUT for ${chord} on ${platform}, got ${JSON.stringify(res)}`);
        assert.equal(res[0]?.platform, platform);
      }
    }
    // Plugin/user cannot spoof emacs Ctrl+x carve-out on Win/Linux; Ctrl+y requires !focus.editable on Win/Linux.
    assert.equal(validateBindings([{ chord: 'Ctrl+x 2', command: 'test.cmd', layer: 'plugin', when: '!focus.editable && !focus.capture && !text.selected' }], { platforms: ['other'] })[0]?.code, 'E_SACRED_SHORTCUT');
    assert.equal(validateBindings([{ chord: 'Ctrl+y', command: 'test.cmd', layer: 'plugin' }], { platforms: ['other'] })[0]?.code, 'E_SACRED_SHORTCUT');
    assert.equal(validateBindings([{ chord: 'Meta+Shift+t', command: 'test.cmd', layer: 'user' }], { platforms: ['mac'] })[0]?.code, 'E_SACRED_SHORTCUT');
    // Even in preset layer, Ctrl+x without the exact !text.selected guard or as single stroke is rejected on Windows/Linux.
    assert.equal(
      validateBindings([{ chord: 'Ctrl+x 2', command: 'layout.split', layer: 'preset', when: '!focus.editable' }], { platforms: ['other'] })[0]?.code,
      'E_SACRED_SHORTCUT',
    );
    assert.equal(
      validateBindings([{ chord: 'Ctrl+x', command: 'layout.split', layer: 'preset', when: '!focus.editable && !focus.capture && !text.selected' }], { platforms: ['other'] })[0]?.code,
      'E_SACRED_SHORTCUT',
    );

    // Prefix shadow vs disjoint when.
    const shadow = validateBindings([
      { chord: 'a', command: 'x.one', layer: 'plugin' },
      { chord: 'a b', command: 'x.two', layer: 'plugin' },
    ]);
    assert.equal(shadow[0]?.code, 'E_PREFIX_SHADOW');
    assert.deepEqual(
      validateBindings([
        { chord: 'a', command: 'x.one', layer: 'plugin', when: "pane.kind == 'list'" },
        { chord: 'a b', command: 'x.two', layer: 'plugin', when: "pane.kind == 'plot'" },
      ]),
      [],
    );

    // Duplicate in same layer rejected; cross-layer override permitted.
    assert.equal(
      validateBindings([
        { chord: 'Mod+k a', command: 'x.one', layer: 'plugin' },
        { chord: 'Mod+k a', command: 'x.two', layer: 'plugin' },
      ])[0]?.code,
      'E_DUPLICATE_CHORD',
    );
    assert.deepEqual(
      validateBindings([
        { chord: 'Mod+k a', command: 'x.one', layer: 'plugin' },
        { chord: 'Mod+k a', command: 'x.two', layer: 'user' },
      ]),
      [],
    );

    // Bare single-key one-way banned; modified or multi-stroke allowed.
    const getDoor = (id: string) => (id === 'item.delete' ? ('one-way' as const) : ('two-way' as const));
    for (const chord of ['d', 'Delete', 'Backspace', 'Space', 'Enter']) {
      assert.equal(
        validateBindings([{ chord, command: 'item.delete', layer: 'plugin' }], { getDoor })[0]?.code,
        'E_BARE_ONE_WAY',
        `expected E_BARE_ONE_WAY for ${chord}`,
      );
    }
    assert.deepEqual(
      validateBindings(
        [
          { chord: 'Mod+Backspace', command: 'item.delete', layer: 'plugin' },
          { chord: 'Mod+k d', command: 'item.delete', layer: 'plugin' },
        ],
        { getDoor },
      ),
      [],
    );
  });

  it('compiles safe boolean WhenExpr without eval and detects predicate overlap', () => {
    const w = compileWhen("!focus.editable && (pane.kind in ['list', 'table'] || pane.count != 1) && plugin.notes.mode == 'nav'");
    assert.equal(
      w.eval((k) => ({ 'focus.editable': false, 'pane.kind': 'table', 'pane.count': 1, 'plugin.notes.mode': 'nav' })[k]),
      true,
    );
    assert.equal(
      w.eval((k) => ({ 'focus.editable': true, 'pane.kind': 'table', 'pane.count': 2, 'plugin.notes.mode': 'nav' })[k]),
      false,
    );
    assert.equal(
      w.eval((k) => ({ 'focus.editable': false, 'pane.kind': 'plot', 'pane.count': 1, 'plugin.notes.mode': 'nav' })[k]),
      false,
    );
    assert.throws(() => compileWhen('unknown.key'), SyntaxError);
    assert.throws(() => compileWhen("pane.kind == 'unterminated"), SyntaxError);
    assert.throws(() => compileWhen('window.alert(1)'), SyntaxError);
    assert.throws(() => compileWhen('focus.editable &&'), SyntaxError);

    assert.equal(whenMayOverlap('focus.editable', '!focus.editable'), false);
    assert.equal(whenMayOverlap("pane.kind in ['list', 'feed']", "pane.kind == 'plot'"), false);
    assert.equal(whenMayOverlap("pane.kind in ['list', 'feed']", "pane.kind == 'feed'"), true);
  });

  it('handles IME/229/Dead/Process, AltGraph, Ctrl+Alt, intl layouts, macOS Alt dead-keys & formatChord', () => {
    assert.equal(formatChord('Mod+Shift+p', 'mac'), '⌘⇧P');
    assert.equal(formatChord('Mod+Shift+p', 'other'), 'Ctrl+Shift+P');
    assert.equal(formatChord('Mod+Period', 'mac'), '⌘.');
    assert.equal(formatChord('Mod+Period', 'other'), 'Ctrl+.');
    assert.equal(canonicalizeChord('Mod+.'), 'Mod+Period');
    assert.equal(canonicalizeChord('Mod+Period'), 'Mod+Period');

    // IME, 229, Process, Dead suppressed across platforms.
    assert.equal(eventToStroke(fakeKeyEvent({ key: 'p', metaKey: true, shiftKey: true, isComposing: true }), 'mac'), null);
    assert.equal(eventToStroke(fakeKeyEvent({ key: 'g', keyCode: 229 }), 'other'), null);
    assert.equal(eventToStroke(fakeKeyEvent({ key: 'Process', code: 'KeyG' }), 'other'), null);
    assert.equal(eventToStroke(fakeKeyEvent({ key: 'Dead', code: 'BracketLeft' }), 'other'), null);

    // AltGraph and Windows/Linux Ctrl+Alt suppressed (never misfires chords on QWERTZ/AZERTY/Polish).
    assert.equal(eventToStroke(fakeKeyEvent({ key: '@', altKey: true, altGraph: true, code: 'KeyQ' }), 'other'), null);
    assert.equal(eventToStroke(fakeKeyEvent({ key: '{', ctrlKey: true, altKey: true, code: 'Digit7' }), 'other'), null);
    assert.equal(eventToStroke(fakeKeyEvent({ key: 'x', ctrlKey: true, altKey: true, code: 'KeyX' }), 'other'), null);

    // Shifted punctuation matches logical key across layouts without double-counting Shift.
    assert.equal(eventToStroke(fakeKeyEvent({ key: '?', shiftKey: true, code: 'Slash' }), 'other'), '?');
    assert.equal(eventToStroke(fakeKeyEvent({ key: '?', shiftKey: true, code: 'KeyM' }), 'other'), '?'); // AZERTY
    assert.equal(eventToStroke(fakeKeyEvent({ key: '+', shiftKey: true, code: 'Equal' }), 'other'), '+');
    assert.equal(eventToStroke(fakeKeyEvent({ key: 'G', shiftKey: true, code: 'KeyG' }), 'other'), 'Shift+g');
    assert.equal(eventToStroke(fakeKeyEvent({ key: 'g', code: 'KeyI' }), 'other'), 'g'); // Dvorak

    // macOS Option+<letter> dead-key / non-ASCII fallback honors layoutMap then ev.code.
    const dvorak = new Map([['KeyB', 'x']]);
    assert.equal(eventToStroke(fakeKeyEvent({ key: 'Dead', altKey: true, code: 'KeyB' }), 'mac', dvorak), 'Alt+x');
    assert.equal(eventToStroke(fakeKeyEvent({ key: 'π', altKey: true, code: 'KeyP' }), 'mac'), 'Alt+p');
  });

  it('runs prefix-trie chords, frozen stroke-1 target, hydra 600ms coalesce, WCAG 2.1.4/2.2.1, inspectKey & unbind', () => {
    let now = 1_000;
    const calls: KeyDispatchRequest[] = [];
    const ac = new AbortController();
    const eng = createKeyEngine({
      platform: 'mac',
      preset: 'vim',
      signal: ac.signal,
      now: () => now,
      onDispatch: (req) => calls.push(req),
    });

    // Conditional Mod+Period only fires while agent.driving is true.
    assert.equal(eng.handleKeyDown(fakeKeyEvent({ key: '.', metaKey: true })), false);
    eng.setContext('agent.driving', true);
    assert.equal(eng.handleKeyDown(fakeKeyEvent({ key: '.', metaKey: true })), true);
    assert.equal(calls.pop()?.command, 'agent.stop_driving');
    eng.setContext('agent.driving', false);

    // Frozen stroke-1 paneId and context survive mid-chord focus/context shifts.
    const paneA = fakeElement({ 'data-pane-id': 'pane-a' });
    const paneB = fakeElement({ 'data-pane-id': 'pane-b' });
    const ctxAc = new AbortController();
    eng.attachContext(paneA, { 'pane.kind': 'list' }, { signal: ctxAc.signal });
    eng.attachContext(paneB, { 'pane.kind': 'plot' }, { signal: ctxAc.signal });
    assert.equal(eng.handleKeyDown(fakeKeyEvent({ key: 'g', target: paneA })), true);
    assert.deepEqual(eng.activeChord.value?.prefix, ['g']);
    // Mid-chord target switches to paneB (kind='plot') and overlay opens; stroke 2 still uses frozen paneA snapshot.
    eng.setContext('overlay.open', true);
    assert.equal(eng.handleKeyDown(fakeKeyEvent({ key: 'g', target: paneB })), true);
    const frozen = calls.pop();
    assert.equal(frozen?.command, 'list.first');
    assert.equal(frozen?.paneId, 'pane-a');
    assert.equal(frozen?.target, paneA);
    assert.equal(eng.activeChord.value, null);
    eng.setContext('overlay.open', false);

    // Non-matching continuation cancels prefix immediately without swallowing keystroke.
    assert.equal(eng.handleKeyDown(fakeKeyEvent({ key: 'g', target: paneA })), true);
    const miss = fakeKeyEvent({ key: 'q', target: paneA });
    assert.equal(eng.handleKeyDown(miss), false);
    assert.equal(miss.prevented, false);
    assert.equal(eng.activeChord.value, null);

    // Hydra mode (Mod+k r) repeats heads with 600ms coalesceKey and exits cleanly on Escape.
    assert.equal(eng.handleKeyDown(fakeKeyEvent({ key: 'k', metaKey: true, target: paneA })), true);
    assert.equal(eng.handleKeyDown(fakeKeyEvent({ key: 'r', target: paneA })), true);
    assert.equal(eng.activeChord.value?.mode, 'hydra');
    assert.equal(eng.handleKeyDown(fakeKeyEvent({ key: 'l', target: paneA })), true);
    assert.equal(eng.handleKeyDown(fakeKeyEvent({ key: 'L', shiftKey: true, target: paneA })), true);
    assert.equal(calls.length, 2);
    assert.deepEqual(calls[0]?.args, { dir: 'right', px: 24 });
    assert.deepEqual(calls[1]?.args, { dir: 'right', px: 96 });
    assert.ok(calls[0]?.coalesceKey?.startsWith('hydra:layout.resize_mode:'));
    assert.equal(calls[0]?.coalesceWindowMs, 600);
    assert.equal(HYDRA_COALESCE_MS, 600);
    assert.equal(RESIZE_HYDRA.id, 'layout.resize_mode');
    assert.equal(eng.handleKeyDown(fakeKeyEvent({ key: 'Escape', target: paneA })), true);
    assert.equal(eng.activeChord.value, null);
    calls.length = 0;

    // WCAG 2.1.4 1-switch single-key prefix disable blocks g/?/Space while preserving Mod+k chords.
    eng.setSingleKeyPrefixesEnabled(false);
    assert.equal(eng.singleKeyPrefixesEnabled.value, false);
    assert.equal(eng.handleKeyDown(fakeKeyEvent({ key: 'g', target: paneA })), false);
    assert.equal(eng.handleKeyDown(fakeKeyEvent({ key: '?', shiftKey: true, target: paneA })), false);
    assert.equal(eng.handleKeyDown(fakeKeyEvent({ key: ' ', target: paneA })), false);
    assert.equal(eng.handleKeyDown(fakeKeyEvent({ key: 'k', metaKey: true, target: paneA })), true);
    assert.equal(eng.handleKeyDown(fakeKeyEvent({ key: 'z', target: paneA })), true);
    assert.equal(calls.pop()?.command, 'layout.zoom');
    eng.setSingleKeyPrefixesEnabled(true);

    // WCAG 2.2.1 chordTimeoutMs: 'none' never expires; multiplier extends timeout proportionally.
    eng.setChordTimeout('none');
    assert.equal(eng.chordTimeoutMs.value, 'none');
    assert.equal(eng.handleKeyDown(fakeKeyEvent({ key: 'k', metaKey: true })), true);
    now += 600_000;
    assert.equal(eng.handleKeyDown(fakeKeyEvent({ key: 't' })), true);
    assert.equal(calls.pop()?.command, 'theme.cycle_scheme');
    eng.setChordTimeout(1000);
    eng.setChordTimeoutMultiplier(3);
    assert.equal(eng.chordTimeoutMs.value, 3000);

    // User layer override + command: null unbind + inspectKey + chordsFor.
    const userAc = new AbortController();
    assert.deepEqual(
      eng.register(
        [
          { chord: 'Mod+Shift+f', command: null, layer: 'user' },
          { chord: 'Mod+k o', command: 'omnibox.focus', layer: 'user' },
        ],
        { signal: userAc.signal },
      ),
      [],
    );
    assert.equal(eng.handleKeyDown(fakeKeyEvent({ key: 'F', metaKey: true, shiftKey: true })), false);
    const inspected = eng.inspectKey('Mod+Shift+f');
    assert.equal(inspected.length, 2);
    assert.match(inspected.find((x) => x.binding.layer === 'preset')?.shadowedBy ?? '', /unbound \(user\)/);
    assert.ok(eng.chordsFor('omnibox.focus').includes('Mod+k o'));
    assert.equal(eng.chordsFor('ui.report_issue').length, 0);
    userAc.abort();
    assert.deepEqual(eng.chordsFor('ui.report_issue'), ['Mod+Shift+f']);

    // Chord dispatch p95 << 16 ms (clients/web/SPEC.md).
    const samples: number[] = [];
    for (let i = 0; i < 200; i++) {
      const t0 = performance.now();
      eng.handleKeyDown(fakeKeyEvent({ key: 'k', metaKey: true }));
      eng.handleKeyDown(fakeKeyEvent({ key: 'z' }));
      samples.push(performance.now() - t0);
    }
    samples.sort((a, b) => a - b);
    assert.ok(samples[Math.floor(samples.length * 0.95)]! < 16, `p95 chord dispatch exceeded 16ms`);
    ctxAc.abort();
    ac.abort();
  });
});

describe('clients/web/core/doors.ts — sealed ConfirmGate, strict taint clamp, scope checks & undo isolation', () => {
  it('enforces write-once sealConfirmHandler (E_CONFIRM_SEALED), fail-closed default, timeout & abort', async () => {
    const intent: ConfirmIntent = {
      commandId: 'record.delete',
      title: 'Delete record',
      summary: 'Permanently delete r-1',
      actionLabel: 'Delete',
      tone: 'danger',
      capabilities: ['state.write'],
      caller: { source: 'pointer', actorLabel: 'You', paneId: 'p1', tainted: false },
    };

    // Unsealed seal fails closed.
    const seal = createConfirmSeal();
    assert.equal(seal.isSealed(), false);
    assert.equal(await seal.request(intent, new AbortController().signal), false);

    // Module-level sealConfirmHandler is write-once and rejects any second caller with E_CONFIRM_SEALED.
    assert.equal(isConfirmSealed(), false);
    assert.equal(await requestConfirm(intent, new AbortController().signal), false);
    sealConfirmHandler(async (i) => i.commandId === 'record.delete');
    assert.equal(isConfirmSealed(), true);
    assert.throws(
      () => sealConfirmHandler(async () => true),
      (err: unknown) => err instanceof DoorError && err.code === 'E_CONFIRM_SEALED',
    );
    assert.equal(await requestConfirm(intent, new AbortController().signal), true);

    // Timeout rejects with E_CONFIRM_TIMEOUT and aborts inner signal.
    let innerAborted = false;
    const slowSeal = createConfirmSeal();
    slowSeal.seal((_i, sig) => new Promise<boolean>((resolve) => {
      sig.addEventListener('abort', () => { innerAborted = true; resolve(false); }, { once: true });
    }));
    await assert.rejects(
      () => slowSeal.request(intent, new AbortController().signal, 15),
      (err: unknown) => err instanceof DoorError && err.code === 'E_CONFIRM_TIMEOUT',
    );
    assert.equal(innerAborted, true);

    // Throwing handler fails closed.
    const errSeal = createConfirmSeal();
    errSeal.seal(async () => { throw new Error('boom'); });
    assert.equal(await errSeal.request(intent, new AbortController().signal), false);
  });

  it('clamps tainted manifests strictly to read-only (stripping ui.navigate, writes, actions, spawn, shell)', async () => {
    const raw: CapabilityManifest = {
      capabilities: [
        'ui.read', 'ui.navigate', 'ui.select', 'ui.layout', 'ui.clipboard',
        'state.read', 'state.read:items', 'state.write', 'state.write:items',
        'plugin.action', 'plugin.action:run', 'agent.spawn', 'shell',
      ],
      reads: ['items', 'notes:*'],
      writes: ['items', '*'],
      tainted: true,
    };
    const clamped = clampTaintedManifest(raw);
    assert.deepEqual(clamped.capabilities, ['ui.read', 'state.read', 'state.read:items']);
    assert.equal(clamped.writes, undefined);
    assert.deepEqual(clamped.reads, ['items', 'notes:*']);
    assert.equal(clamped.tainted, true);
    assert.equal(Object.isFrozen(clamped), true);

    assert.equal(can('ui.read', raw), true);
    assert.equal(can('state.read:items', raw), true);
    assert.equal(can('ui.navigate', raw), false);
    assert.equal(can('state.write', raw), false);
    assert.equal(can('shell', raw), false);
    assert.equal(canRead('items', raw), true);
    assert.equal(canRead('notes:42', raw), true);
    assert.equal(canRead('secrets', raw), false);
    assert.equal(canWrite('items', raw), false);

    const scoped: CapabilityManifest = {
      capabilities: ['state.read', 'state.write'],
      reads: ['items'],
      writes: ['items'],
    };
    assert.equal(canRead('items', scoped), true);
    assert.equal(canRead('other', scoped), false);
    assert.equal(canWrite('items', scoped), true);
    assert.equal(canWrite('other', scoped), false);
    assert.equal(can('state.write:items', scoped), true);
    assert.equal(can('state.write:other', scoped), false);
    assert.equal(can('state.write', { capabilities: ['state.write'] }), false);
    assert.equal(can('state.write', { capabilities: ['state.write'], writes: [] }), false);
    assert.equal(can('state.read', { capabilities: ['state.read'] }), false);
    assert.equal(can('state.read', { capabilities: ['state.read'], reads: [] }), false);
    assert.equal(can('state.write:items', { capabilities: ['state.write'] }), false);
    assert.equal(can('state.write:items', { capabilities: ['state.write:items'] }), false);
    assert.equal(canWrite('items', { capabilities: ['state.write:items'] }), false);
    assert.equal(can('state.write:items', { capabilities: ['state.write:items'], writes: ['items'] }), true);
    assert.equal(canWrite('items', { capabilities: ['state.write:items'], writes: ['items'] }), true);
    assert.equal(can('state.write:other', { capabilities: ['state.write:items'], writes: ['*'] }), false);
    assert.equal(can('plugin.action:', FIRST_PARTY_MANIFEST), false);
    assert.equal(canWrite('anything', FIRST_PARTY_MANIFEST), true);

    // FIFO confirm queue (1 active + 4 queued, 6th rejected) + immediate queued abort wake-up.
    const fifo = createConfirmSeal();
    const gates: { id: string; resolve: (v: boolean) => void }[] = [];
    fifo.seal((intent) => new Promise<boolean>((resolve) => { gates.push({ id: intent.commandId, resolve }); }));
    const mkIntent = (commandId: string): ConfirmIntent => ({
      commandId, title: 'T', summary: 'S', actionLabel: 'Go', tone: 'warn', capabilities: [],
      caller: { source: 'webmcp', actorLabel: 'Agent', paneId: null, tainted: false },
    });
    const qAcs = Array.from({ length: 6 }, () => new AbortController());
    const ps = qAcs.map((a, i) => fifo.request(mkIntent(`c.${i}`), a.signal, 5_000));
    assert.equal(await ps[5], false, '6th concurrent confirm (> 1 visible + 4 queued) fails closed');
    await Promise.resolve();
    assert.equal(gates.length, 1 && gates[0]?.id === 'c.0' ? 1 : 0);
    qAcs[1]!.abort();
    assert.equal(await ps[1], false, 'queued confirm resolves immediately on abort');
    gates[0]!.resolve(true);
    assert.equal(await ps[0], true);
    for (const i of [2, 3, 4]) {
      await new Promise((r) => setTimeout(r, 0));
      assert.equal(gates[gates.length - 1]?.id, `c.${i}`);
      gates[gates.length - 1]!.resolve(i === 3);
      assert.equal(await ps[i], i === 3);
    }
  });

  it('isolates 50-entry human undo ring from agent batches, merges 600ms coalesceKey & guards version conflicts', async () => {
    const log: string[] = [];
    const versions = new Map<string, number>([['node:n1', 3]]);
    const stack = createUndoStack({ getVersion: (k) => versions.get(k) });

    // Interleave human edit H1, multi-step agent turn B1 (A1, A2), human edit H2.
    stack.push({ id: 'h1', commandId: 'doc.edit', label: 'H1', timestamp: 100, source: 'keyboard', undo: () => { log.push('undo:h1'); }, redo: () => { log.push('redo:h1'); } });
    stack.push({ id: 'a1', batchId: 'turn-1', commandId: 'doc.edit', label: 'A1', timestamp: 110, source: 'webmcp', undo: () => { log.push('undo:a1'); } });
    stack.push({ id: 'a2', batchId: 'turn-1', commandId: 'doc.edit', label: 'A2', timestamp: 120, source: 'webmcp', undo: () => { log.push('undo:a2'); } });
    stack.push({ id: 'h2', commandId: 'doc.edit', label: 'H2', timestamp: 130, source: 'pointer', undo: () => { log.push('undo:h2'); }, redo: () => { log.push('redo:h2'); } });

    // Rolling back agent batch leaves H1 and H2 untouched and reverses A2 then A1.
    const batch = await stack.undoAgentBatch('turn-1');
    assert.equal(batch?.batchId, 'turn-1');
    assert.deepEqual(log, ['undo:a2', 'undo:a1']);
    assert.equal(stack.humanEntries().length, 2);

    // Human undo pops H2 (or source-filtered keyboard pops H1) and supports redo.
    log.length = 0;
    await stack.undo({ source: 'keyboard' });
    assert.deepEqual(log, ['undo:h1']);
    await stack.redo({ source: 'keyboard' });
    assert.deepEqual(log, ['undo:h1', 'redo:h1']);
    await stack.undo();
    assert.equal(log.pop(), 'undo:h1');
    await stack.undo();
    assert.equal(log.pop(), 'undo:h2');
    assert.equal(stack.humanEntries().length, 0);

    // 600ms coalesceKey merges consecutive steps while preserving first undo and latest redo.
    let size = 100;
    stack.push({ id: 'r1', commandId: 'layout.resize', label: 'R1', timestamp: 1000, source: 'keyboard', undo: () => { size = 100; }, redo: () => { size = 124; } }, { coalesceKey: 'resize', coalesceWindowMs: 600 });
    stack.push({ id: 'r2', commandId: 'layout.resize', label: 'R2', timestamp: 1400, source: 'keyboard', undo: () => { size = 124; }, redo: () => { size = 148; } }, { coalesceKey: 'resize', coalesceWindowMs: 600 });
    stack.push({ id: 'r3', commandId: 'layout.resize', label: 'R3', timestamp: 2200, source: 'keyboard', undo: () => { size = 148; }, redo: () => { size = 172; } }, { coalesceKey: 'resize', coalesceWindowMs: 600 });
    size = 172;
    assert.equal(stack.humanEntries().length, 2);
    await stack.undo();
    assert.equal(size, 148);
    await stack.undo();
    assert.equal(size, 100);
    await stack.redo();
    assert.equal(size, 148);
    stack.clear();

    // 50-entry human cap + agent flood never evicts human entries.
    for (let i = 0; i < HUMAN_UNDO_LIMIT + 5; i++) {
      stack.push({ id: `u${i}`, commandId: 'c.x', label: `${i}`, timestamp: i, source: 'pointer', undo: () => {} });
    }
    assert.equal(stack.humanEntries().length, 50);
    assert.equal(stack.humanEntries()[0]?.id, 'u5');
    for (let i = 0; i < 60; i++) {
      stack.push({ id: `ag${i}`, batchId: `b${i}`, commandId: 'c.x', label: `${i}`, timestamp: i, source: 'server', undo: () => {} });
    }
    assert.equal(stack.humanEntries().length, 50);
    assert.equal(stack.humanEntries()[0]?.id, 'u5');

    // expectedVersion conflict rejects with E_VERSION_CONFLICT.
    stack.push({
      id: 'v1', commandId: 'node.patch', label: 'V1', timestamp: 999, source: 'pointer',
      expectedVersion: { key: 'node:n1', version: 2 },
      undo: () => { throw new Error('must not run'); },
    });
    await assert.rejects(
      () => stack.undo(),
      (err: unknown) => err instanceof DoorError && err.code === 'E_VERSION_CONFLICT',
    );
  });
});

describe('clients/web/core/dispatch.ts & clients/web/core/drivable.ts — 5-trigger dispatch, E_HUMAN_ACTIVE, expectEpoch & refs', () => {
  it('routes all triggers innermost->outermost, enforces schema/doors/taint/confirm/offline/human-active & emits lifecycle', async () => {
    let now = 10_000;
    let offline = false;
    let approve = true;
    const seenIntents: ConfirmIntent[] = [];
    const seal = createConfirmSeal();
    seal.seal(async (intent) => {
      seenIntents.push(intent);
      return approve;
    });
    const undoStack = createUndoStack();
    const events: DispatchLifecycleEvent[] = [];
    const disp = createDispatcher({
      confirmSeal: seal,
      undoStack,
      now: () => now,
      isOffline: () => offline,
    });
    const evAc = new AbortController();
    disp.onDispatch((e) => events.push(e), evAc.signal);

    // UUIDv7 clientOpId format & depth<=5 schema enforcement.
    assert.match(mintClientOpId(), /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
    let deep: Record<string, unknown> = { type: 'string' };
    for (let i = 0; i < MAX_SCHEMA_DEPTH + 1; i++) deep = { type: 'object', properties: { a: deep } };
    assert.match(validateJsonSchema(deep, { a: { a: { a: { a: { a: { a: 'x' } } } } } }) ?? '', /depth/i);

    // Mandatory confirm on door: 'one-way'.
    const ac = new AbortController();
    assert.throws(() => disp.registerCommand(null, {
      id: 'bad.delete', title: 'Bad', description: 'Missing confirm', door: 'one-way', capabilities: ['state.write'],
      run: () => 'nope',
    }, ac.signal));

    // Innermost -> outermost responder walk across all 5 trigger sources + frame/mount.
    const outer = fakeElement({ 'data-pane-id': 'pane-1' });
    const inner = fakeElement({}, outer);
    const hitLog: string[] = [];
    disp.registerCommand(outer, {
      id: 'item.select', title: 'Select', description: 'Select item', door: 'two-way', capabilities: ['ui.select'],
      argsSchema: { type: 'object', required: ['id'], properties: { id: { type: 'string', maxLength: 16 } }, additionalProperties: false },
      run: (args, ctx) => ({
        value: `outer:${String(args['id'])}:${ctx.source}`,
        undo: () => { hitLog.push(`undo:outer:${ctx.source}`); },
      }),
    }, ac.signal);
    const innerAc = new AbortController();
    disp.registerCommand(inner, {
      id: 'item.select', title: 'Select Inner', description: 'Select inner item', door: 'two-way', capabilities: ['ui.select'],
      argsSchema: { type: 'object', required: ['id'], properties: { id: { type: 'string', maxLength: 16 } }, additionalProperties: false },
      run: (args, ctx) => ({
        value: `inner:${String(args['id'])}:${ctx.source}`,
        undoToast: true,
        undo: () => { hitLog.push(`undo:inner:${ctx.source}`); },
      }),
    }, innerAc.signal);

    const sources: readonly CommandSource[] = ['pointer', 'keyboard', 'omnibox', 'webmcp', 'server', 'frame', 'mount'];
    const agentManifest: CapabilityManifest = { capabilities: ['ui.read', 'ui.select', 'state.read', 'state.write'], reads: ['*'], writes: ['*'] };
    for (const source of sources) {
      const r = await disp.dispatch<string>('item.select', { id: 'k1' }, {
        source, target: inner, manifest: agentManifest, ...(source === 'webmcp' || source === 'server' ? { batchId: `b-${source}` } : {}),
      });
      assert.equal(r.ok, true, `${source} failed: ${JSON.stringify(r)}`);
      if (r.ok) assert.equal(r.value, `inner:k1:${source}`);
    }
    innerAc.abort();
    const fallback = await disp.dispatch<string>('item.select', { id: 'k2' }, { source: 'pointer', target: inner });
    assert.equal(fallback.ok && fallback.value, 'outer:k2:pointer');

    // Schema boundary rejects bad agent args.
    const badArgs = await disp.dispatch('item.select', { id: 'k1', extra: 1 }, { source: 'webmcp', target: outer, manifest: agentManifest });
    assert.equal(!badArgs.ok && badArgs.code, 'E_INVALID_ARGS');

    // Tainted manifest blocks all two-way and one-way commands (even with zero capabilities or ui.navigate).
    disp.registerCommand(null, {
      id: 'view.go', title: 'Go', description: 'Navigate', door: 'two-way', capabilities: ['ui.navigate'],
      run: () => 'went',
    }, ac.signal);
    const taintRes = await disp.dispatch('view.go', {}, {
      source: 'webmcp',
      manifest: { capabilities: ['ui.read', 'ui.navigate', 'state.write'], tainted: true },
    });
    assert.equal(!taintRes.ok && taintRes.code, 'E_TAINT_BLOCKED');

    // One-way command enforces offline gate, host-fixed frozen ConfirmIntent, cancel, and approve.
    let deleted = 0;
    disp.registerCommand(outer, {
      id: 'item.purge', title: 'Purge', description: 'Purge item', door: 'one-way', capabilities: ['state.write'],
      confirm: (args) => ({ title: 'Purge item', summary: `Purge ${String(args['id'])}`, actionLabel: 'Purge Forever', tone: 'danger' }),
      run: () => { deleted++; return 'purged'; },
    }, ac.signal);

    offline = true;
    const offRes = await disp.dispatch('item.purge', { id: 'x' }, { source: 'pointer', target: outer });
    assert.equal(!offRes.ok && offRes.code, 'E_OFFLINE_ONE_WAY');
    assert.equal(deleted, 0);
    offline = false;

    approve = false;
    const cancelRes = await disp.dispatch('item.purge', { id: 'x' }, { source: 'webmcp', actorLabel: 'Agent w1', target: outer, manifest: agentManifest });
    assert.equal(!cancelRes.ok && cancelRes.code, 'E_CANCELLED');
    assert.equal(deleted, 0);
    assert.equal(seenIntents[0]?.caller.source, 'webmcp');
    assert.equal(seenIntents[0]?.caller.actorLabel, 'Agent w1');
    assert.equal(seenIntents[0]?.caller.paneId, 'pane-1');
    assert.equal(Object.isFrozen(seenIntents[0]), true);

    approve = true;
    const okOneWay = await disp.dispatch('item.purge', { id: 'x' }, { source: 'pointer', target: outer });
    assert.equal(okOneWay.ok, true);
    assert.equal(deleted, 1);
    assert.ok(events.some((e) => e.phase === 'confirm' && e.commandId === 'item.purge'));

    // E_HUMAN_ACTIVE rejects agent writes during active edit window, pointer gesture, or IME composition.
    disp.noteHumanInput('pane-1');
    const locked = await disp.dispatch('item.select', { id: 'k3' }, { source: 'webmcp', target: outer, manifest: agentManifest });
    assert.equal(!locked.ok && locked.code, 'E_HUMAN_ACTIVE');
    now += HUMAN_ACTIVE_WINDOW_MS + 1;
    const unlocked = await disp.dispatch('item.select', { id: 'k3' }, { source: 'webmcp', target: outer, manifest: agentManifest });
    assert.equal(unlocked.ok, true);

    disp.setHumanLock('pointer', true, 'pane-1');
    const gLock = await disp.dispatch('item.select', { id: 'k4' }, { source: 'server', target: outer, manifest: agentManifest });
    assert.equal(!gLock.ok && gLock.code, 'E_HUMAN_ACTIVE');
    disp.setHumanLock('pointer', false, 'pane-1');

    disp.setHumanLock('composition', true, 'pane-1');
    const imeLock = await disp.dispatch('item.select', { id: 'k5' }, { source: 'webmcp', target: outer, manifest: agentManifest });
    assert.equal(!imeLock.ok && imeLock.code, 'E_HUMAN_ACTIVE');
    // Unrelated pane stays unlocked for non-focus-changing commands while pane-1 is locked.
    const otherPane = fakeElement({ 'data-pane-id': 'pane-2' });
    disp.registerCommand(otherPane, {
      id: 'item.tag', title: 'Tag', description: 'Tag item', door: 'two-way', capabilities: ['state.write'],
      run: () => 'tagged',
    }, ac.signal);
    const otherOk = await disp.dispatch('item.tag', {}, { source: 'webmcp', target: otherPane, manifest: agentManifest });
    assert.equal(otherOk.ok, true);
    disp.setHumanLock('composition', false, 'pane-1');
    now += HUMAN_ACTIVE_WINDOW_MS + 1;

    // stopAgentDriving aborts in-flight agent calls immediately.
    disp.registerCommand(null, {
      id: 'job.wait', title: 'Wait', description: 'Wait on signal', door: 'two-way', capabilities: ['ui.select'],
      run: (_a, ctx) => new Promise((_res, rej) => { ctx.signal.addEventListener('abort', () => rej(new Error('aborted')), { once: true }); }),
    }, ac.signal);
    const inflight = disp.dispatch('job.wait', {}, { source: 'webmcp', manifest: agentManifest });
    assert.equal(disp.isAgentDriving(), true);
    assert.equal(disp.stopAgentDriving(), 1);
    const aborted = await inflight;
    assert.equal(!aborted.ok && aborted.code, 'E_ABORTED');
    assert.equal(disp.isAgentDriving(), false);

    evAc.abort();
    ac.abort();
  });

  it('enforces monotonic non-recycled refs, virtual itemKey, mandatory expectEpoch (E_STALE_TARGET), taint & teardown', async () => {
    const undoStack = createUndoStack();
    const disp = createDispatcher({ undoStack });
    const reg = createDrivableRegistry(disp);
    const pane = fakeElement({ 'data-pane-id': 'p-main' });
    const tableEl = fakeElement({}, pane);

    // Virtualized 50k-row backing array (no per-row DOM nodes needed).
    const selected: string[] = [];
    let tainted = false;
    const ac1 = new AbortController();
    const h1 = reg.attachDrivable(tableEl, {
      kind: 'table',
      key: 'table:items',
      label: 'Items',
      tainted: () => tainted,
      state: () => ({ total: 50_000, selected: [...selected] }),
      commands: [
        {
          id: 'table.inspect_row', title: 'Inspect', description: 'Read row', door: 'read', capabilities: ['ui.read'],
          run: (args) => ({ row: args['itemKey'] ?? null }),
        },
        {
          id: 'table.select_row', title: 'Select Row', description: 'Select virtualized row by itemKey',
          door: 'two-way', capabilities: ['ui.select'],
          run: (args) => {
            const k = String(args['itemKey'] ?? '');
            selected.push(k);
            return { value: k, undo: () => { const i = selected.indexOf(k); if (i >= 0) selected.splice(i, 1); } };
          },
        },
      ],
    }, { signal: ac1.signal });

    const snap1 = reg.enumerate()[0]!;
    assert.equal(snap1.ref, h1.ref);
    assert.equal(snap1.key, 'table:items');
    assert.equal(snap1.stateEpoch, 1);
    assert.equal(snap1.paneId, 'p-main');

    const agent = {
      source: 'webmcp' as const,
      manifest: { capabilities: ['ui.read', 'ui.select'] as const },
      batchId: 'turn-42',
    };

    // Read works without expectEpoch (incl. off-screen virtual itemKey).
    const readOk = await reg.act({ key: 'table:items', itemKey: 'row-49999', command: 'table.inspect_row' }, agent);
    assert.equal(readOk.ok, true);

    // Non-read agent call WITHOUT expectEpoch rejects with E_STALE_TARGET and zero side effects.
    const missingEpoch = await reg.act({ key: 'table:items', itemKey: 'row-49999', command: 'table.select_row' }, agent);
    assert.equal(!missingEpoch.ok && missingEpoch.code, 'E_STALE_TARGET');
    assert.equal(selected.length, 0);

    // Matching expectEpoch applies to virtualized itemKey.
    const okAct = await reg.act({ key: 'table:items', itemKey: 'row-49999', command: 'table.select_row', expectEpoch: 1 }, agent);
    assert.equal(okAct.ok, true);
    assert.deepEqual(selected, ['row-49999']);

    // bumpEpoch invalidates stale expectEpoch and returns fresh snapshot with stateEpoch === 2.
    h1.bumpEpoch();
    const stale = await reg.act({ ref: h1.ref, itemKey: 'row-2', command: 'table.select_row', expectEpoch: 1 }, agent);
    assert.equal(!stale.ok && stale.code, 'E_STALE_TARGET');
    if (!stale.ok) assert.equal((stale.snapshot as { stateEpoch: number }).stateEpoch, 2);
    assert.deepEqual(selected, ['row-49999']);

    // Surface taint clamps caller manifest strictly to read-only.
    tainted = true;
    const taintBlocked = await reg.act({ ref: h1.ref, itemKey: 'row-2', command: 'table.select_row', expectEpoch: 2 }, agent);
    assert.equal(!taintBlocked.ok && taintBlocked.code, 'E_TAINT_BLOCKED');
    const taintRead = await reg.act({ ref: h1.ref, itemKey: 'row-2', command: 'table.inspect_row' }, agent);
    assert.equal(taintRead.ok, true);
    tainted = false;

    // Atomic batch undo rolls back agent action.
    await undoStack.undoAgentBatch('turn-42');
    assert.deepEqual(selected, []);

    // State > 4 KiB guarded on attach/inspect.
    ac1.abort();
    assert.equal(reg.enumerate().length, 0);
    const ac2 = new AbortController();
    const h2 = reg.attachDrivable(tableEl, {
      kind: 'table', key: 'table:items', label: 'Items 2', state: () => ({ total: 0 }),
    }, { signal: ac2.signal });
    assert.notEqual(h2.ref, h1.ref, 'monotonic ref must never be recycled after abort');
    ac2.abort();

    const ac3 = new AbortController();
    reg.attachDrivable(tableEl, {
      kind: 'blob', label: 'TooBig', state: () => ({ ok: 1, huge: 'x'.repeat(MAX_STATE_BYTES + 32) }),
    }, { signal: ac3.signal });
    const bounded = reg.enumerate()[0]!;
    assert.ok(new TextEncoder().encode(JSON.stringify(bounded.state)).length <= MAX_STATE_BYTES);
    assert.equal(bounded.state['_truncated'], true);
    ac3.abort();

    // Unbind-after-binding order independence, malformed/deep WhenExpr, and expose.webmcp === 'never' block.
    assert.equal(validateBindings([
      { chord: 'Mod+k z a', command: 'layout.zoom_all', layer: 'user' },
      { chord: 'Mod+k z', command: null, layer: 'user' },
    ]).length, 0);
    assert.equal(validateBindings([{ chord: 'Mod+Shift+k', command: 'x.y', when: 'plugin.a..b' }])[0]?.code, 'E_INVALID_WHEN');
    assert.equal(validateBindings([{ chord: 'Mod+Shift+k', command: 'x.y', when: `${'('.repeat(40)}true${')'.repeat(40)}` }])[0]?.code, 'E_INVALID_WHEN');

    const ac4 = new AbortController();
    const h4 = reg.attachDrivable(tableEl, {
      kind: 'secret', key: 'sec:box', label: 'Box', state: () => ({}),
      commands: [{
        id: 'secret.local_only', title: 'Local', description: 'Human-only command',
        door: 'read', capabilities: ['ui.read'], expose: { webmcp: 'never' }, run: () => 'nope',
      }],
    }, { signal: ac4.signal });
    const neverAct = await reg.act({ ref: h4.ref, command: 'secret.local_only' }, agent);
    assert.equal(!neverAct.ok && neverAct.code, 'E_NOT_FOUND');
    const neverDisp = await disp.dispatch('secret.local_only', {}, { source: 'webmcp', target: tableEl, manifest: FIRST_PARTY_MANIFEST });
    assert.equal(!neverDisp.ok && neverDisp.code, 'E_CAP_DENIED');
    const humanOk = await disp.dispatch('secret.local_only', {}, { source: 'keyboard', target: tableEl });
    assert.equal(humanOk.ok && humanOk.value, 'nope');
    ac4.abort();
  });

  it('prevents R1 security & edge-case regressions across doors, key, dispatch, and drivable', async () => {
    const { validateJsonSchema } = await import('../core/dist/dispatch.js');
    const { getResponderChain, isEditableElement, isElementInert, isElementVisible, isRovingTypeaheadActive } =
      await import('../core/dist/focus.js');

    // 1. P0: ancestor drivable spec.tainted() propagates to child inspectRef/enumerate/act + throw rollback.
    const confirm = createConfirmSeal();
    confirm.seal(async () => true);
    const disp = createDispatcher({ confirmSeal: confirm });
    const reg = createDrivableRegistry(disp);
    const rootAc = new AbortController();
    const parentEl = fakeElement({ 'data-pane-id': 'pane-t' });
    const childEl = fakeElement({}, parentEl);
    let childRan = false;
    let parentTainted = true;
    reg.attachDrivable(parentEl, {
      kind: 'frame', key: 'frame:ext', label: 'External', state: () => ({}), tainted: () => parentTainted,
    }, { signal: rootAc.signal });
    const childH = reg.attachDrivable(childEl, {
      kind: 'item', key: 'item:1', label: 'Child', state: () => ({ _truncated: false, big: 'z'.repeat(MAX_STATE_BYTES + 16) }),
      commands: [{
        id: 'item.mutate', title: 'Mutate', description: 'Mutate child',
        door: 'two-way', capabilities: ['state.write'], run: () => { childRan = true; return 'mutated'; },
      }],
    }, { signal: rootAc.signal });
    assert.equal(reg.isSurfaceTainted(childEl), true);
    assert.equal(reg.inspectRef(childH.ref)?.tainted, true);
    assert.equal(reg.inspectRef(childH.ref)?.state['_truncated'], true);
    const caller = { source: 'webmcp' as const, manifest: FIRST_PARTY_MANIFEST };
    const blockedChild = await reg.act({ ref: childH.ref, command: 'item.mutate', expectEpoch: 1 }, caller);
    assert.equal(!blockedChild.ok && blockedChild.code, 'E_TAINT_BLOCKED');
    assert.equal(childRan, false);

    // Ref+key mismatch & non-object args rejected; post-confirm epoch/taint TOCTOU blocked.
    parentTainted = false;
    const mismatch = await reg.act({ ref: childH.ref, key: 'wrong:key', command: 'item.mutate', expectEpoch: 1 }, caller);
    assert.equal(!mismatch.ok && mismatch.code, 'E_NOT_FOUND');
    const badArgs = await reg.act({ ref: childH.ref, command: 'item.mutate', args: [] as unknown as Record<string, unknown>, expectEpoch: 1 }, caller);
    assert.equal(!badArgs.ok && badArgs.code, 'E_INVALID_ARGS');

    const postConfirmSeal = createConfirmSeal();
    let bumpDuringConfirm: (() => void) | null = null;
    postConfirmSeal.seal(async () => { bumpDuringConfirm?.(); return true; });
    const d2 = createDispatcher({ confirmSeal: postConfirmSeal });
    const r2 = createDrivableRegistry(d2);
    let oneWayRan = false;
    const owH = r2.attachDrivable(parentEl, {
      kind: 'doc', key: 'doc:1', label: 'Doc', state: () => ({}),
      commands: [{
        id: 'doc.destroy', title: 'Destroy', description: 'Delete doc',
        door: 'one-way', capabilities: ['state.write'],
        confirm: () => ({ title: 'Delete', summary: 'Permanent', tone: 'danger' }),
        run: () => { oneWayRan = true; },
      }],
    }, { signal: rootAc.signal });
    bumpDuringConfirm = () => owH.bumpEpoch();
    const postStale = await r2.act({ ref: owH.ref, command: 'doc.destroy', expectEpoch: 1 }, caller);
    assert.equal(!postStale.ok && postStale.code, 'E_STALE_TARGET');
    assert.equal(oneWayRan, false);

    // attachDrivable rolls back completely if a later registerCommand throws.
    const badEl = fakeElement({ 'data-pane-id': 'pane-t' });
    assert.throws(() => reg.attachDrivable(badEl, {
      kind: 'bad', key: 'bad:node', label: 'Bad', state: () => ({}),
      commands: [
        { id: 'good.first', title: 'First', description: 'Valid', door: 'read', capabilities: ['ui.read'], run: () => 1 },
        { id: 'BAD_ID', title: 'Second', description: 'Invalid id', door: 'read', capabilities: ['ui.read'], run: () => 2 },
      ],
    }, { signal: rootAc.signal }), TypeError);
    assert.deepEqual(reg.enumerate({ key: 'bad:node' }), []);
    assert.equal(disp.resolveCommand('good.first', badEl), null);

    // 2. P1: prototype-property lookup bypass in validateJsonSchema & canonicalizeChord + non-finite numbers.
    assert.ok(validateJsonSchema({ type: 'object', properties: { a: { type: 'string' } }, additionalProperties: false }, { toString: 123 }));
    assert.ok(validateJsonSchema({ type: 'object', properties: { a: { type: 'string' } }, additionalProperties: false }, { valueOf: 1, hasOwnProperty: 2 }));
    assert.ok(validateJsonSchema({}, Number.NaN));
    assert.ok(validateJsonSchema({}, Number.POSITIVE_INFINITY));
    assert.equal(canonicalizeChord('constructor'), null);
    assert.equal(canonicalizeChord('constructor+a'), null);
    assert.equal(canonicalizeChord('toString'), null);
    assert.equal(canonicalizeChord('__proto__+k'), null);

    // 3. P1: macOS Cmd+Shift+Z editable passthrough, Option+e Dead in editable, scoped bare one-way block,
    // same-layer null+rebind, chordsFor shadowing, observable signals (no .v), WCAG 2.2.1 RESIZE_HYDRA,
    // non-Element target, sat 2^N budget & pane.count != true, and target: null abort cleanup.
    const kAc = new AbortController();
    const fired: string[] = [];
    let kNow = 1_000;
    disp.registerCommand(parentEl, {
      id: 'item.delete', title: 'Delete', description: 'Scoped delete',
      door: 'one-way', capabilities: ['state.write'],
      confirm: () => ({ title: 'Del', summary: 'Del' }), run: () => {},
    }, rootAc.signal);
    const macEng = createKeyEngine({
      platform: 'mac', preset: 'standard', target: null, signal: kAc.signal, now: () => kNow,
      getDoor: (id, t) => disp.getDoor(id, t),
      onDispatch: (req) => fired.push(req.command),
    });
    assert.equal('v' in (macEng.activeChord as unknown as Record<string, unknown>), false);
    const chordEvents: (string | null)[] = [];
    const unsub = macEng.activeChord.subscribe((c) => chordEvents.push(c ? c.mode : null));

    // macOS engine rejects Mod+Shift+t and unguarded Mod+Shift+z, and passes Cmd+Shift+Z & Option+e Dead through in editables.
    assert.equal(macEng.register([{ chord: 'Mod+Shift+t', command: 'steal.tab' }], { signal: kAc.signal })[0]?.code, 'E_SACRED_SHORTCUT');
    assert.equal(macEng.register([{ chord: 'Mod+Shift+z', command: 'steal.redo' }], { signal: kAc.signal })[0]?.code, 'E_SACRED_SHORTCUT');
    assert.equal(macEng.register([{ chord: 'Alt+e', command: 'alt.accent' }], { signal: kAc.signal }).length, 0);
    macEng.setContext('focus.editable', true);
    assert.equal(macEng.handleKeyDown(fakeKeyEvent({ key: 'z', code: 'KeyZ', metaKey: true, shiftKey: true })), false);
    assert.equal(macEng.handleKeyDown(fakeKeyEvent({ key: 'Dead', code: 'KeyE', altKey: true })), false);
    assert.deepEqual(fired, []);
    macEng.setContext('focus.editable', false);
    assert.equal(macEng.handleKeyDown(fakeKeyEvent({ key: 'Dead', code: 'KeyE', altKey: true })), true);
    assert.deepEqual(fired.splice(0), ['alt.accent']);

    // Scoped one-way command registered on bare 'd' is refused at handleKeyDown for parentEl.
    assert.equal(macEng.register([{ chord: 'd', command: 'item.delete', when: '!focus.editable' }], { signal: kAc.signal }).length, 0);
    assert.equal(macEng.handleKeyDown(fakeKeyEvent({ key: 'd', code: 'KeyD', target: parentEl })), false);
    assert.deepEqual(fired, []);

    // Same-layer command: null unbinds preset and lets user rebind fire + report consistently in inspectKey & chordsFor.
    assert.equal(macEng.register([
      { chord: 'Mod+k z', command: null, layer: 'user' },
      { chord: 'Mod+k z', command: 'custom.zoom', layer: 'user' },
    ], { signal: kAc.signal }).length, 0);
    assert.deepEqual(macEng.inspectKey('Mod+k z').filter((i) => i.active).map((i) => i.binding.command), ['custom.zoom']);
    assert.deepEqual(macEng.chordsFor('custom.zoom'), ['Mod+k z']);
    assert.deepEqual(macEng.chordsFor('layout.zoom'), []);
    macEng.handleKeyDown(fakeKeyEvent({ key: 'k', code: 'KeyK', metaKey: true }));
    macEng.handleKeyDown(fakeKeyEvent({ key: 'z', code: 'KeyZ' }));
    assert.deepEqual(fired.splice(0), ['custom.zoom']);
    assert.deepEqual(chordEvents, ['prefix', null]);

    // User override without null also shadows lower-layer chordsFor.
    assert.equal(macEng.register([{ chord: 'Mod+k x', command: 'custom.close', layer: 'user' }], { signal: kAc.signal }).length, 0);
    assert.deepEqual(macEng.chordsFor('layout.close_pane'), []);
    assert.deepEqual(macEng.chordsFor('custom.close'), ['Mod+k x']);

    // Pillar 3 (QW-7): chordsFor skips layout-forcing getSelection()/sel.toString() for static hints
    // while dynamic text.selected predicates still inspect sel.toString() on keypress dispatch.
    {
      let selCalls = 0, toStrCalls = 0, selText = '';
      const selDoc: Record<string, unknown> = {
        activeElement: null,
        querySelectorAll: () => [],
        getElementById: () => null,
        defaultView: {
          getSelection: () => {
            selCalls++;
            return { isCollapsed: false, rangeCount: 1, toString: () => { toStrCalls++; return selText; } };
          },
        },
      };
      const selEl = {
        nodeType: 1, tagName: 'DIV', isConnected: true, parentElement: null, ownerDocument: selDoc,
        getAttribute: () => null, hasAttribute: () => false, closest: () => null,
      };
      selDoc['activeElement'] = selEl;
      const prevDoc = (globalThis as Record<string, unknown>)['document'];
      (globalThis as Record<string, unknown>)['document'] = selDoc;
      const sAc = new AbortController();
      const fired: string[] = [];
      try {
        const sEng = createKeyEngine({
          platform: 'mac', preset: 'minimal', target: null, signal: sAc.signal,
          getDoor: () => 'read',
          onDispatch: (req) => fired.push(req.command),
        });
        assert.deepEqual(sEng.register([
          { chord: 'Mod+Shift+s', command: 'hint.static', layer: 'plugin' },
          { chord: 'Mod+Shift+y', command: 'sel.base', layer: 'plugin' },
          { chord: 'Mod+Shift+y', command: 'sel.copy', when: 'text.selected', layer: 'user' },
        ], { signal: sAc.signal }), []);
        assert.deepEqual(sEng.chordsFor('hint.static'), ['Mod+Shift+s']);
        assert.equal(selCalls, 0, 'static chordsFor must not call getSelection()');
        assert.equal(toStrCalls, 0, 'static chordsFor must not call sel.toString()');
        // Shadowed by text.selected: still avoids layout-forcing sel.toString() during hint lookup.
        assert.deepEqual(sEng.chordsFor('sel.base'), []);
        assert.equal(toStrCalls, 0, 'selection-shadowed chordsFor hint must not call sel.toString()');
        // Keypress dispatch checks real sel.toString(): empty string -> base, non-empty -> sel.copy.
        sEng.handleKeyDown(fakeKeyEvent({ key: 'y', code: 'KeyY', metaKey: true, shiftKey: true, target: selEl }));
        selText = 'hello';
        sEng.handleKeyDown(fakeKeyEvent({ key: 'y', code: 'KeyY', metaKey: true, shiftKey: true, target: selEl }));
        assert.deepEqual(fired, ['sel.base', 'sel.copy']);
        assert.ok(toStrCalls >= 2, 'keypress dispatch must evaluate sel.toString()');
      } finally {
        sAc.abort();
        if (prevDoc === undefined) delete (globalThis as Record<string, unknown>)['document'];
        else (globalThis as Record<string, unknown>)['document'] = prevDoc;
      }
    }

    // RESIZE_HYDRA respects setChordTimeout('none') and non-Element targets never throw.
    assert.equal(RESIZE_HYDRA.timeoutMs, undefined);
    macEng.setChordTimeout('none');
    assert.equal(macEng.handleKeyDown(fakeKeyEvent({ key: 'k', code: 'KeyK', metaKey: true, target: { nodeType: 9 } })), true);
    assert.equal(macEng.handleKeyDown(fakeKeyEvent({ key: 'r', code: 'KeyR', target: { nodeType: 3 } })), true);
    assert.equal(macEng.activeChord.value?.mode, 'hydra');
    assert.deepEqual(getResponderChain({ nodeType: 9 } as unknown as Element), []);
    assert.equal(isEditableElement({ nodeType: 3 } as unknown as Element), false);
    assert.equal(isElementInert({ nodeType: 9 } as unknown as Element), false);
    assert.equal(isElementVisible({ nodeType: 9 } as unknown as Element), false);
    assert.equal(isRovingTypeaheadActive({ nodeType: 9 } as unknown as Element), false);

    // setPreset rebuilds table before notifying synchronous preset subscribers.
    let subChords: readonly string[] = [];
    const unsubPreset = macEng.preset.subscribe(() => { subChords = macEng.chordsFor('ui.undo'); });
    macEng.setPreset('minimal');
    assert.deepEqual(subChords, []);
    macEng.setPreset('standard');
    assert.deepEqual(subChords, ['Mod+z']);
    unsubPreset();

    // target: null abort clears active chord/hydra and cancels pending timers + blocks post-abort enterHydra.
    kAc.abort();
    assert.equal(macEng.activeChord.value, null);
    macEng.enterHydra(RESIZE_HYDRA);
    assert.equal(macEng.activeChord.value, null);
    unsub();

    // sat bounded step budget (25 disjunctive clauses against unsat tail hits 4096 cap cleanly) + non-boolean != true soundness.
    const bigCnf = Array.from({ length: 25 }, (_, i) => `(plugin.a.x${i} || plugin.a.y${i})`).join(' && ');
    const t0 = performance.now();
    assert.equal(whenMayOverlap(bigCnf, 'focus.editable && !focus.editable'), true);
    assert.ok(performance.now() - t0 < 200, 'whenMayOverlap must stay bounded on unsat 25-clause CNF');
    assert.equal(whenMayOverlap('pane.count != true', 'pane.count == 2'), true);
    assert.equal(whenMayOverlap('focus.editable != true', 'focus.editable'), false);

    // 4. P1: createConfirmSeal never deadlocks after a hung handler times out or aborts + queued timeout starts on show.
    const hungSeal = createConfirmSeal();
    let seenCalls = 0;
    hungSeal.seal((intent) => {
      seenCalls++;
      return intent.commandId === 'c.1' ? new Promise<boolean>(() => {}) : Promise.resolve(true);
    });
    const baseIntent = (commandId: string): ConfirmIntent => ({
      commandId, title: 'T', summary: 'S', actionLabel: 'OK', tone: 'warn', capabilities: [],
      caller: { source: 'keyboard', actorLabel: 'User', paneId: null, tainted: false },
    });
    await assert.rejects(() => hungSeal.request(baseIntent('c.1'), new AbortController().signal, 15), (e: unknown) => e instanceof DoorError && e.code === 'E_CONFIRM_TIMEOUT');
    assert.equal(await hungSeal.request(baseIntent('c.2'), new AbortController().signal, 40), true);
    assert.equal(seenCalls, 2);

    // 5. P1/P2: undoAgentBatch allows multiple sequential edits to same entity + redo() checks post-undo version.
    let ver = 1;
    const vStack = createUndoStack({ getVersion: () => ver });
    vStack.push({ id: 'a1', batchId: 'b1', commandId: 'n.edit', label: 'e1', timestamp: 1, source: 'webmcp', expectedVersion: { key: 'node:1', version: 2 }, undo: () => { ver = 1; } });
    ver = 3;
    vStack.push({ id: 'a2', batchId: 'b1', commandId: 'n.edit', label: 'e2', timestamp: 2, source: 'webmcp', expectedVersion: { key: 'node:1', version: 3 }, undo: () => { ver = 2; } });
    const undone = await vStack.undoAgentBatch('b1');
    assert.equal(undone?.entries.length, 2);
    assert.equal(ver, 1);

    ver = 2;
    vStack.push({
      id: 'h1', commandId: 'n.edit', label: 'h1', timestamp: 3, source: 'keyboard',
      expectedVersion: { key: 'node:1', version: 2 },
      undo: () => { ver = 1; },
      redo: () => { ver = 2; },
    });
    await vStack.undo();
    assert.equal(ver, 1);
    await vStack.redo();
    assert.equal(ver, 2);
    await vStack.undo();
    ver = 99; // remote edit while undone must fail redo()
    await assert.rejects(() => vStack.redo(), (e: unknown) => e instanceof DoorError && e.code === 'E_VERSION_CONFLICT');

    // 6. P1: dispatch throwing before-listener never leaks isAgentDriving + observeHumanActivity clears on blur/visibilitychange.
    let dNow = 10_000;
    const d3 = createDispatcher({ now: () => dNow });
    d3.registerCommand(null, { id: 'layout.focus', title: 'Focus', description: 'Focus pane', door: 'two-way', capabilities: ['ui.navigate'], run: () => 'ok' }, rootAc.signal);
    const badSubAc = new AbortController();
    d3.onDispatch((ev) => { if (ev.phase === 'before') throw new Error('boom-before'); }, badSubAc.signal);
    const bRes = await d3.dispatch('layout.focus', {}, { source: 'webmcp', manifest: FIRST_PARTY_MANIFEST });
    assert.equal(!bRes.ok && bRes.code, 'E_HANDLER_FAILED');
    assert.equal(d3.isAgentDriving(), false);
    badSubAc.abort();

    const bus = new EventTarget();
    const obsAc = new AbortController();
    d3.observeHumanActivity(bus, obsAc.signal);
    bus.dispatchEvent(new Event('pointerdown'));
    assert.equal(d3.isHumanActive(null, true), true);
    bus.dispatchEvent(new Event('blur'));
    dNow += 3_500;
    assert.equal(d3.isHumanActive(null, true), false);
    const afterIdle = await d3.dispatch('layout.focus', {}, { source: 'webmcp', manifest: FIRST_PARTY_MANIFEST });
    assert.equal(afterIdle.ok && afterIdle.value, 'ok');
    bus.dispatchEvent(new Event('compositionstart'));
    assert.equal(d3.isHumanActive(null, true), true);
    bus.dispatchEvent(new Event('visibilitychange'));
    dNow += 3_500;
    assert.equal(d3.isHumanActive(null, true), false);
    obsAc.abort();
    rootAc.abort();
  });
});

