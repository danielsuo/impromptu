// Prefix-trie chords, WhenExpr, 4 domain-free presets, hydra modes, IME/intl & WCAG 2.1.4/2.2.1 (clients/web/SPEC.md).

import type { DoorClass } from './doors';
import {
  getResponderChain, getTopFocusLayer, hasOpenOverlay, isEditableElement,
  isRovingTypeaheadActive, registerEscapePreemptor, resolvePaneId,
} from './focus';

export interface ReadonlySignal<T> { readonly value: T; peek(): T; }
export interface SubscribableSignal<T> extends ReadonlySignal<T> {
  subscribe(listener: (value: T) => void): () => void;
}
export type ChordString = string;
export type WhenExpr = string;
export type KeymapLayer = 'builtin' | 'preset' | 'plugin' | 'user' | 'hydra';
export type KeymapPresetId = 'minimal' | 'standard' | 'vim' | 'emacs';
export type KeyPlatform = 'mac' | 'other';
export type ContextValue = string | number | boolean;
export type ContextKey =
  | 'focus.editable' | 'focus.capture' | 'focus.activatable' | 'focus.composite' | 'focus.layer'
  | 'text.selected' | 'pane.kind' | 'pane.count' | 'pane.zoomed' | 'view.id' | 'layout.tier'
  | 'overlay.open' | 'sync.offline' | 'agent.driving' | 'platform.mac' | `plugin.${string}.${string}`;

export interface KeyBinding {
  readonly chord: ChordString;
  readonly command: string | null;
  readonly args?: Readonly<Record<string, unknown>>;
  readonly when?: WhenExpr;
  readonly layer?: KeymapLayer;
}

export type KeyConflictCode =
  | 'E_PREFIX_SHADOW' | 'E_DUPLICATE_CHORD' | 'E_SACRED_SHORTCUT'
  | 'E_BARE_ONE_WAY' | 'E_INVALID_CHORD' | 'E_INVALID_WHEN';

export interface KeyConflict {
  readonly code: KeyConflictCode;
  readonly chord: ChordString;
  readonly binding: KeyBinding;
  readonly existing?: KeyBinding;
  readonly platform?: KeyPlatform;
  readonly message: string;
}

export interface HydraHead {
  readonly key: string;
  readonly label: string;
  readonly command: string;
  readonly args?: Readonly<Record<string, unknown>>;
  readonly exit?: boolean;
}

export interface HydraSpec {
  readonly id: string;
  readonly title: string;
  readonly heads: readonly HydraHead[];
  readonly timeoutMs?: number | 'none';
}

export interface ChordContinuation {
  readonly prefix: readonly string[];
  readonly mode: 'prefix' | 'hydra';
  readonly options: readonly { readonly key: string; readonly label: string; readonly command?: string; readonly isGroup: boolean }[];
}

export interface KeyInspection { readonly binding: KeyBinding; readonly active: boolean; readonly shadowedBy?: string; }

export interface KeyDispatchRequest {
  readonly command: string;
  readonly args?: Readonly<Record<string, unknown>>;
  readonly target: Element | null;
  readonly paneId: string | null;
  readonly chord: ChordString;
  readonly coalesceKey?: string;
  readonly coalesceWindowMs?: number;
}

export interface KeyEngineOptions {
  readonly preset?: KeymapPresetId;
  readonly platform?: KeyPlatform;
  readonly chordTimeoutMs?: number | 'none';
  readonly singleKeyPrefixesEnabled?: boolean;
  readonly target?: EventTarget | null;
  readonly signal: AbortSignal;
  readonly getDoor?: (commandId: string, target: Element | null) => DoorClass | undefined;
  readonly getCommandTitle?: (commandId: string) => string | undefined;
  readonly hydras?: Readonly<Record<string, HydraSpec>>;
  readonly now?: () => number;
  readonly onDispatch: (req: KeyDispatchRequest) => void;
}

export interface KeyEngine {
  readonly preset: SubscribableSignal<KeymapPresetId>;
  readonly activeChord: SubscribableSignal<ChordContinuation | null>;
  readonly singleKeyPrefixesEnabled: SubscribableSignal<boolean>;
  readonly chordTimeoutMs: SubscribableSignal<number | 'none'>;
  register(bindings: readonly KeyBinding[], opts: { readonly signal: AbortSignal }): readonly KeyConflict[];
  enterHydra(spec: HydraSpec, target?: Element | null): void;
  attachContext(el: HTMLElement, values: Readonly<Record<string, ContextValue>>, opts: { readonly signal: AbortSignal }): void;
  setContext(key: ContextKey, value: ContextValue | undefined): void;
  inspectKey(chord: ChordString): readonly KeyInspection[];
  chordsFor(commandId: string): readonly ChordString[];
  formatChord(chord: ChordString): string;
  setPreset(preset: KeymapPresetId): readonly KeyConflict[];
  setSingleKeyPrefixesEnabled(enabled: boolean): void;
  setChordTimeout(timeoutMs: number | 'none'): void;
  setChordTimeoutMultiplier(multiplier: number | 'none'): void;
  setLayoutMap(map: ReadonlyMap<string, string> | null): void;
  cancelChord(): boolean;
  evaluateWhen(expr: WhenExpr, target?: Element | null): boolean;
  handleKeyDown(ev: KeyboardEvent): boolean;
}

export const KEYMAP_PRESET_IDS: readonly KeymapPresetId[] = Object.freeze(['minimal', 'standard', 'vim', 'emacs']);
export const DEFAULT_CHORD_TIMEOUT_MS = 1500;
export const DEFAULT_HYDRA_TIMEOUT_MS = 4000;
export const HYDRA_COALESCE_MS = 600;

type Mod = 'Mod' | 'Ctrl' | 'Alt' | 'Shift' | 'Meta';
const dict = <V extends string = string>(o: Record<string, V>): Record<string, V> => Object.assign(Object.create(null) as Record<string, V>, o);
const LRANK: Record<KeymapLayer, number> = { builtin: 0, preset: 1, plugin: 2, user: 3, hydra: 4 };
const MODS: readonly Mod[] = ['Mod', 'Ctrl', 'Alt', 'Shift', 'Meta'];
const MOD_ALIAS = dict<Mod>({
  mod: 'Mod', ctrl: 'Ctrl', control: 'Ctrl', alt: 'Alt', option: 'Alt', opt: 'Alt',
  shift: 'Shift', meta: 'Meta', cmd: 'Meta', command: 'Meta', super: 'Meta', win: 'Meta',
});
const PUNCT = dict({
  Period: '.', Comma: ',', Slash: '/', Backslash: '\\', Semicolon: ';', Quote: "'",
  Backquote: '`', Minus: '-', Equal: '=', BracketLeft: '[', BracketRight: ']',
});
const KEYS = dict<string>({
  escape: 'Escape', esc: 'Escape', enter: 'Enter', return: 'Enter', tab: 'Tab',
  space: 'Space', ' ': 'Space', backspace: 'Backspace', delete: 'Delete', del: 'Delete',
  insert: 'Insert', home: 'Home', end: 'End', pageup: 'PageUp', pagedown: 'PageDown',
  arrowup: 'ArrowUp', up: 'ArrowUp', arrowdown: 'ArrowDown', down: 'ArrowDown',
  arrowleft: 'ArrowLeft', left: 'ArrowLeft', arrowright: 'ArrowRight', right: 'ArrowRight', plus: '+',
});
for (const [k, v] of Object.entries(PUNCT)) { KEYS[k.toLowerCase()] = k; KEYS[v] = k; }
const DISP = dict({ ...PUNCT, ArrowUp: '↑', ArrowDown: '↓', ArrowLeft: '←', ArrowRight: '→', Escape: 'Esc' });
const MAC_D = dict({ Enter: '↩', Tab: '⇥', Backspace: '⌫', Delete: '⌦', Space: '␣', Escape: '⎋' });
const SPUNCT = new Set('?!@#$%^&*()_+{}|:"<>~');
const MOD_EV = new Set(['Control', 'Shift', 'Alt', 'Meta', 'AltGraph', 'CapsLock', 'NumLock', 'ScrollLock', 'Fn', 'Hyper', 'Super', 'OS', 'Compose']);
const asEl = (v: unknown): Element | null => (v && typeof v === 'object' && (v as Node).nodeType === 1 ? (v as Element) : null);

export const detectPlatform = (): KeyPlatform =>
  typeof navigator !== 'undefined' && /mac|iphone|ipad|ipod/i.test(`${navigator.platform ?? ''} ${navigator.userAgent ?? ''}`) ? 'mac' : 'other';

interface Stroke { m: Set<Mod>; k: string; t: string; }
const normKey = (r: string): string | null => {
  if (r.length === 1) {
    const l = r.toLowerCase();
    if ((l >= 'a' && l <= 'z') || (r >= '0' && r <= '9') || SPUNCT.has(r)) return l;
  }
  return KEYS[r.toLowerCase()] ?? (/^f([1-9]|1\d|2[0-4])$/i.test(r) ? `F${r.slice(1)}` : null);
};

function parseStroke(raw: string): Stroke | null {
  const s = raw.trim();
  if (!s) return null;
  const ps = s === '+' ? ['+'] : s.endsWith('++') ? [...s.slice(0, -2).split('+'), '+'] : s.split('+');
  if (ps.some((p) => !p)) return null;
  const m = new Set<Mod>();
  for (const p of ps.slice(0, -1)) { const x = MOD_ALIAS[p.toLowerCase()]; if (!x || m.has(x)) return null; m.add(x); }
  const leaf = ps[ps.length - 1]!;
  if (ps.length === 1 && leaf.length === 1 && leaf >= 'A' && leaf <= 'Z') m.add('Shift');
  const k = normKey(leaf);
  if (!k) return null;
  if (SPUNCT.has(k)) m.delete('Shift');
  const o = MODS.filter((x) => m.has(x));
  return { m, k, t: o.length ? `${o.join('+')}+${k}` : k };
}

function parseChord(c: ChordString): Stroke[] | null {
  const ps = c.trim().split(/\s+/).filter(Boolean);
  if (!ps.length || ps.length > 4) return null;
  const out = ps.map(parseStroke);
  return out.every(Boolean) ? (out as Stroke[]) : null;
}

export const canonicalizeChord = (c: ChordString): string | null => parseChord(c)?.map((s) => s.t).join(' ') ?? null;
export const expandChord = (c: ChordString, p: KeyPlatform = detectPlatform()): string | null => parseChord(c)?.map((s) => expand(s, p)).join(' ') ?? null;

const expandMods = (m: Set<Mod>, p: KeyPlatform): Set<string> =>
  new Set(Array.from(m, (x) => (x === 'Mod' ? (p === 'mac' ? 'Meta' : 'Ctrl') : x)));
const expand = (s: Stroke, p: KeyPlatform): string => {
  const m = expandMods(s.m, p);
  if (SPUNCT.has(s.k)) m.delete('Shift');
  return [...(['Ctrl', 'Alt', 'Shift', 'Meta'] as const).filter((x) => m.has(x)), s.k].join('+');
};
const isBare = (s: Stroke): boolean => !s.m.size || (s.m.size === 1 && s.m.has('Shift') && (s.k.length === 1 || s.k in PUNCT));
const isSingle = (s: Stroke): boolean => isBare(s) && (s.k.length === 1 || s.k === 'Space' || s.k in PUNCT);

export function formatChord(chord: ChordString, p: KeyPlatform = detectPlatform()): string {
  const ps = parseChord(chord);
  return !ps ? chord : ps.map((s) => {
    const m = expandMods(s.m, p);
    const k = (p === 'mac' ? MAC_D[s.k] : undefined) ?? DISP[s.k] ?? (s.k.length === 1 && m.size ? s.k.toUpperCase() : s.k);
    return p === 'mac'
      ? `${m.has('Ctrl') ? '⌃' : ''}${m.has('Alt') ? '⌥' : ''}${m.has('Meta') ? '⌘' : ''}${m.has('Shift') ? '⇧' : ''}${k}`
      : [...(['Ctrl', 'Alt', 'Shift', 'Meta'] as const).filter((x) => m.has(x)), k].join('+');
  }).join(' ');
}

export function eventToStroke(ev: KeyboardEvent, p: KeyPlatform = detectPlatform(), map?: ReadonlyMap<string, string> | null): string | null {
  if (ev.isComposing || ev.keyCode === 229 || !ev.key || ev.key === 'Process' || ev.key === 'Unidentified') return null;
  if (MOD_EV.has(ev.key) || ev.getModifierState?.('AltGraph') || (p !== 'mac' && ev.ctrlKey && ev.altKey && !ev.metaKey)) return null;
  let rk = ev.key;
  if (p === 'mac' && ev.altKey && !ev.ctrlKey && !ev.metaKey && ev.code) {
    const lm = map?.get(ev.code);
    rk = lm?.length === 1 ? lm : /^Key[A-Z]$/.test(ev.code) ? ev.code[3]!.toLowerCase() : /^Digit\d$/.test(ev.code) ? ev.code[5]! : rk;
  }
  const k = rk === 'Dead' ? null : normKey(rk);
  if (!k) return null;
  const m = [ev.ctrlKey && 'Ctrl', ev.altKey && 'Alt', ev.shiftKey && !SPUNCT.has(k) && 'Shift', ev.metaKey && 'Meta'].filter(Boolean);
  return [...m, k].join('+');
}

const BOOL_CTX = new Set([
  'focus.editable', 'focus.capture', 'focus.activatable', 'focus.composite',
  'text.selected', 'pane.zoomed', 'overlay.open', 'sync.offline', 'agent.driving', 'platform.mac',
]);
const CTX = new Set([...BOOL_CTX, 'focus.layer', 'pane.kind', 'pane.count', 'view.id', 'layout.tier']);
const okCtx = (k: string): k is ContextKey => CTX.has(k) || /^plugin\.[\w-]+(\.[\w-]+)+$/i.test(k);

type Ast =
  | [0, boolean] | [1, ContextKey] | [2, Ast] | [3, Ast, Ast] | [4, Ast, Ast]
  | [5, ContextKey, ContextValue] | [6, ContextKey, ContextValue] | [7, ContextKey, ContextValue[]];

function parseWhen(src: string): Ast {
  const s = src.trim();
  if (!s) return [0, true];
  const toks: [string, ContextValue][] = [];
  const re = /\s+|(&&|\|\||==|!=|[!()[\],])|'((?:\\.|[^'\\])*)'|"((?:\\.|[^"\\])*)"|(-?\d+(?:\.\d+)?)|([a-zA-Z_][\w.-]*)|(.)/gy;
  for (let m: RegExpExecArray | null; (m = re.exec(s)); ) {
    if (m[1]) toks.push([m[1], m[1]]);
    else if (m[2] !== undefined || m[3] !== undefined) toks.push(['v', (m[2] ?? m[3]!).replace(/\\(.)/g, '$1')]);
    else if (m[4]) toks.push(['v', Number(m[4])]);
    else if (m[5]) toks.push(m[5] === 'true' || m[5] === 'false' ? ['v', m[5] === 'true'] : [m[5] === 'in' ? 'in' : 'id', m[5]]);
    else if (m[6]) throw new SyntaxError(`Bad token '${m[6]}'`);
  }
  let [p, dep] = [0, 0];
  const lit = (): ContextValue => { const t = toks[p++]; if (t?.[0] !== 'v') throw new SyntaxError('Expected literal'); return t[1]; };
  const or = (): Ast => { let l = and(); while (toks[p]?.[0] === '||') { p++; l = [4, l, and()]; } return l; };
  const and = (): Ast => { let l = un(); while (toks[p]?.[0] === '&&') { p++; l = [3, l, un()]; } return l; };
  const un = (): Ast => {
    if (++dep > 32) throw new SyntaxError('Expr too deep');
    try {
      const t = toks[p++];
      if (!t) throw new SyntaxError('Unexpected end');
      if (t[0] === '!') return [2, un()];
      if (t[0] === '(') { const x = or(); if (toks[p++]?.[0] !== ')') throw new SyntaxError('Missing )'); return x; }
      if (t[0] === 'v' && typeof t[1] === 'boolean') return [0, t[1]];
      if (t[0] !== 'id' || !okCtx(t[1] as string)) throw new SyntaxError(`Unknown key '${String(t[1])}'`);
      const [k, op] = [t[1] as ContextKey, toks[p]?.[0]];
      if (op === '==' || op === '!=') { p++; return op === '==' ? [5, k, lit()] : [6, k, lit()]; }
      if (op === 'in') {
        if (p++, toks[p++]?.[0] !== '[') throw new SyntaxError('Expected [');
        const vs: ContextValue[] = [];
        while (toks[p] && toks[p]![0] !== ']') { if (vs.length && toks[p++]?.[0] !== ',') throw new SyntaxError('Expected ,'); if (toks[p]?.[0] !== ']') vs.push(lit()); }
        if (toks[p++]?.[0] !== ']') throw new SyntaxError('Missing ]');
        return [7, k, vs];
      }
      return [1, k];
    } finally { dep--; }
  };
  const a = or();
  if (p !== toks.length) throw new SyntaxError('Trailing token');
  return a;
}

const evAst = (a: Ast, g: (k: ContextKey) => unknown): boolean => {
  switch (a[0]) {
    case 0: return a[1];
    case 1: return Boolean(g(a[1]));
    case 2: return !evAst(a[1], g);
    case 3: return evAst(a[1], g) && evAst(a[2], g);
    case 4: return evAst(a[1], g) || evAst(a[2], g);
    case 5: return g(a[1]) === a[2];
    case 6: return g(a[1]) !== a[2];
    case 7: return a[2].includes(g(a[1]) as ContextValue);
  }
};

export interface CompiledWhen { readonly source: string; eval(get: (key: ContextKey) => unknown): boolean; }
interface WEntry extends CompiledWhen { readonly a: Ast; }
const wCache = new Map<string, WEntry>();
const W_TRUE: WEntry = { source: '', a: [0, true], eval: () => true };
function getW(expr?: WhenExpr): WEntry {
  const s = (expr ?? '').trim();
  if (!s) return W_TRUE;
  let w = wCache.get(s);
  if (!w) {
    const a = parseWhen(s);
    if (wCache.size >= 512) wCache.delete(wCache.keys().next().value!);
    w = { source: s, a, eval: (g) => evAst(a, g) };
    wCache.set(s, w);
  }
  return w;
}
export const compileWhen = (expr?: WhenExpr): CompiledWhen => getW(expr);

function sat(
  goals: readonly [Ast, boolean][],
  lim = { n: 4096 },
  b = new Map<string, boolean>(),
  eq = new Map<string, ContextValue[]>(),
  ne = new Map<string, ContextValue[]>(),
): boolean {
  if (--lim.n <= 0) return true;
  if (!goals.length) {
    return Array.from(eq).every(([k, vs]) => vs.some((v) => !(ne.get(k) ?? []).includes(v) && (!b.has(k) || Boolean(v) === b.get(k)))) &&
      Array.from(b).every(([k, v]) => !BOOL_CTX.has(k) || !(ne.get(k) ?? []).includes(v));
  }
  const [[a, pos], ...rest] = goals as [[Ast, boolean], ...[Ast, boolean][]];
  if (a[0] === 0) return a[1] === pos && sat(rest, lim, b, eq, ne);
  if (a[0] === 2) return sat([[a[1], !pos], ...rest], lim, b, eq, ne);
  if (a[0] === 3 || a[0] === 4) {
    return (a[0] === 3) === pos
      ? sat([[a[1], pos], [a[2], pos], ...rest], lim, b, eq, ne)
      : sat([[a[1], pos], ...rest], lim, new Map(b), new Map(eq), new Map(ne)) || sat([[a[2], pos], ...rest], lim, b, eq, ne);
  }
  if (a[0] === 1) return (!b.has(a[1]) || b.get(a[1]) === pos) && (b.set(a[1], pos), sat(rest, lim, b, eq, ne));
  if ((a[0] === 5 || a[0] === 6) && typeof a[2] === 'boolean' && BOOL_CTX.has(a[1])) {
    const want = ((a[0] === 5) === pos) === a[2];
    return (!b.has(a[1]) || b.get(a[1]) === want) && (b.set(a[1], want), sat(rest, lim, b, eq, ne));
  }
  const [k, vs, want]: [ContextKey, ContextValue[], boolean] =
    a[0] === 7 ? [a[1], a[2], pos] : a[0] === 5 ? [a[1], [a[2]], pos] : [a[1], [a[2]], !pos];
  if (want) { const cur = eq.get(k); const nxt = cur ? vs.filter((v) => cur.includes(v)) : vs; if (!nxt.length) return false; eq.set(k, nxt); }
  else ne.set(k, [...(ne.get(k) ?? []), ...vs]);
  return sat(rest, lim, b, eq, ne);
}

export const whenMayOverlap = (a?: WhenExpr, b?: WhenExpr): boolean => sat([[getW(a).a, true], [getW(b).a, true]]);

const SACRED_RAW = [
  ...'c x v a w t n r l q h m + = - 0 Tab'.split(' ').map((k) => `Mod+${k}`),
  ...'t n r i j c Escape'.split(' ').map((k) => `Mod+Shift+${k}`),
  ...'w t n Tab Shift+Tab PageUp PageDown'.split(' ').map((k) => `Ctrl+${k}`),
  ...'Tab F4 ArrowLeft ArrowRight Space Escape'.split(' ').map((k) => `Alt+${k}`),
  'F5', 'F11', 'F12', 'Tab', 'Shift+Tab',
];
const expSet = (list: readonly string[], p: KeyPlatform): Set<string> => new Set(list.map((c) => expand(parseStroke(c)!, p)));
const SACRED: Record<KeyPlatform, Set<string>> = { mac: expSet(SACRED_RAW, 'mac'), other: expSet(SACRED_RAW, 'other') };
// Native text-editing undo/redo chords (incl. Windows/Linux Ctrl+Y redo) pass through in editables.
const UNDO_KEYS: Record<KeyPlatform, Set<string>> = {
  mac: expSet(['Mod+z', 'Mod+Shift+z'], 'mac'),
  other: expSet(['Mod+z', 'Mod+Shift+z', 'Ctrl+y'], 'other'),
};

const DIRS = [['h', 'left'], ['j', 'down'], ['k', 'up'], ['l', 'right'], ['ArrowLeft', 'left'], ['ArrowDown', 'down'], ['ArrowUp', 'up'], ['ArrowRight', 'right']] as const;
const NO_CAP = '!focus.capture';
const BARE_C = ['!focus.editable', NO_CAP, '!overlay.open'] as const;
const STRICT_C = ['!focus.editable', NO_CAP, '!focus.activatable', '!focus.composite', '!overlay.open'] as const;
const SINGLE = STRICT_C.join(' && ');
export function applyAutoSafetyGuard(chord: ChordString, when?: WhenExpr): string {
  const t = (when ?? '').trim(), st = chord ? parseChord(chord) : null, f = st?.[0];
  if (!st || !f) return t;
  const cs = (!f.m.size && (f.k === 'Space' || f.k === 'Enter')) || (st.length >= 2 && isSingle(f))
    ? STRICT_C : isSingle(f) ? BARE_C : null;
  if (!cs) return t;
  if (!t) return cs.join(' && ');
  let a: Ast;
  try { a = getW(t).a; } catch { return `${cs.join(' && ')} && (${t})`; }
  const miss = cs.filter((c) => sat([[a, true], [[1, c.slice(1) as ContextKey], true]]));
  return miss.length ? `${a[0] === 4 ? `(${t})` : t} && ${miss.join(' && ')}` : t;
}
const LIST = `${SINGLE} && pane.kind in ['list', 'feed', 'table']`;
const EMACS_W = '!focus.editable && !focus.capture && !text.selected';
const pb = (chord: string, command: string, when?: string, args?: Readonly<Record<string, unknown>>): KeyBinding =>
  ({ chord, command, layer: 'preset', ...(args ? { args } : {}), ...(when ? { when } : {}) });

export const RESIZE_HYDRA: HydraSpec = Object.freeze({
  id: 'layout.resize_mode', title: 'Resize pane',
  heads: Object.freeze<HydraHead[]>([
    ...[24, 96].flatMap((px) => DIRS.map(([k, dir]) => ({ key: px > 24 ? `Shift+${k}` : k, label: `${dir} ${px}px`, command: 'layout.resize', args: { dir, px } }))),
    { key: '=', label: 'Equalize', command: 'layout.equalize', exit: true },
  ]),
});

const NO_MOD = `${NO_CAP} && !(focus.layer in ['modal', 'confirm'])`;
const slots = (p: string, w: string): KeyBinding[] =>
  [1, 2, 3, 4, 5, 6, 7, 8, 9].map((slot) => pb(p + slot, 'layout.switch_view', w, { slot }));
const MINIMAL: KeyBinding[] = [
  pb('Mod+Shift+p', 'omnibox.focus'),
  pb('Mod+p', 'omnibox.focus'),
  pb('Mod+Shift+f', 'ui.report_issue'),
  ...slots('Mod+', NO_MOD),
  pb('Mod+Period', 'agent.stop_driving', 'agent.driving'),
];
const STANDARD: KeyBinding[] = [
  ...MINIMAL,
  pb('F6', 'focus.cycle_region', undefined, { dir: 1 }),
  pb('Shift+F6', 'focus.cycle_region', undefined, { dir: -1 }),
  pb('Mod+z', 'ui.undo', '!focus.editable'),
  pb('Mod+Shift+z', 'ui.redo', '!focus.editable'),
  pb('Mod+k \\', 'layout.split', NO_CAP, { orientation: 'horizontal' }),
  pb('Mod+k -', 'layout.split', NO_CAP, { orientation: 'vertical' }),
  ...DIRS.map(([k, dir]) => pb(`Mod+k ${k}`, 'layout.focus', NO_CAP, { dir })),
  ...([['Mod+k', 'omnibox.focus'], ['z', 'layout.zoom'], ['=', 'layout.equalize'], ['x', 'layout.close_pane'],
    ['p', 'layout.toggle_pin'], ['d', 'layout.toggle_float'], ['r', 'layout.resize_mode'],
    ['t', 'theme.cycle_scheme'], ['s', 'ui.open_settings'], ['?', 'key.show_help']] as const).map(([k, c]) => pb(`Mod+k ${k}`, c, NO_CAP)),
  ...slots('g ', SINGLE),
  pb('g i', 'focus.primary_input', SINGLE),
  pb('?', 'key.show_help', SINGLE),
];
const VIM: KeyBinding[] = [
  ...STANDARD,
  pb('Space w s', 'layout.split', SINGLE, { orientation: 'vertical' }),
  pb('Space w v', 'layout.split', SINGLE, { orientation: 'horizontal' }),
  ...DIRS.slice(0, 4).map(([k, dir]) => pb(`Space w ${k}`, 'layout.focus', SINGLE, { dir })),
  ...([['z', 'layout.zoom'], ['=', 'layout.equalize'], ['c', 'layout.close_pane'], ['r', 'layout.resize_mode'],
    ['p', 'layout.toggle_pin'], ['d', 'layout.toggle_float']] as const).map(([k, c]) => pb(`Space w ${k}`, c, SINGLE)),
  ...([['j', 'list.next'], ['k', 'list.prev'], ['g g', 'list.first'], ['Shift+g', 'list.last'], ['/', 'list.filter']] as const).map(([k, c]) => pb(k, c, LIST)),
];
const EMACS: KeyBinding[] = [
  ...STANDARD,
  pb('Ctrl+x 2', 'layout.split', EMACS_W, { orientation: 'vertical' }),
  pb('Ctrl+x 3', 'layout.split', EMACS_W, { orientation: 'horizontal' }),
  ...([['0', 'layout.close_pane'], ['1', 'layout.zoom'], ['o', 'layout.next_pane'], ['+', 'layout.equalize'], ['b', 'omnibox.focus']] as const)
    .map(([k, c]) => pb(`Ctrl+x ${k}`, c, EMACS_W)),
];
const PRESETS: Record<KeymapPresetId, readonly KeyBinding[]> = { minimal: MINIMAL, standard: STANDARD, vim: VIM, emacs: EMACS };
const EMACS_SET = new Set<KeyBinding>(EMACS);
export const getPresetBindings = (id: KeymapPresetId): readonly KeyBinding[] => [...PRESETS[id]];

interface Row { b: KeyBinding; layer: KeymapLayer; rank: number; st: Stroke[]; seq: string[]; canon: string; w: WEntry; single: boolean; }
export interface ValidateBindingsOptions { readonly platforms?: readonly KeyPlatform[]; readonly getDoor?: (commandId: string) => DoorClass | undefined; }

function isSacred(s: Stroke, len: number, p: KeyPlatform, b: KeyBinding): boolean {
  const r = expand(s, p);
  if (UNDO_KEYS[p].has(r)) return whenMayOverlap(b.when, 'focus.editable');
  if (r === 'Ctrl+x' && p !== 'mac' && len >= 2 && EMACS_SET.has(b) && s.m.has('Ctrl') && !s.m.has('Mod') &&
      !whenMayOverlap(b.when, 'focus.editable || focus.capture || text.selected')) return false;
  return SACRED[p].has(r);
}

function compile(list: readonly KeyBinding[], active: KeyPlatform, opts: ValidateBindingsOptions): { ok: Row[]; bad: KeyConflict[] } {
  const [plats, ok, bad]: [readonly KeyPlatform[], Row[], KeyConflict[]] = [opts.platforms ?? [active], [], []];
  const items = list.map((b, i) => ({ b, i, rank: LRANK[b.layer ?? 'user'], u: b.command === null ? 0 : 1 }))
    .sort((a, c) => a.rank - c.rank || a.u - c.u || a.i - c.i);
  for (const { b, rank } of items) {
    const [layer, st] = [b.layer ?? 'user', parseChord(b.chord)];
    if (!st) { bad.push({ code: 'E_INVALID_CHORD', chord: b.chord, binding: b, message: b.chord }); continue; }
    const canon = st.map((s) => s.t).join(' ');
    let w: WEntry;
    try { w = getW(b.when); } catch (e) { bad.push({ code: 'E_INVALID_WHEN', chord: canon, binding: b, message: (e as Error).message }); continue; }
    if (b.command !== null) {
      const sp = plats.find((p) => isSacred(st[0]!, st.length, p, b));
      if (sp) { bad.push({ code: 'E_SACRED_SHORTCUT', chord: canon, binding: b, platform: sp, message: canon }); continue; }
      if (st.length === 1 && isBare(st[0]!) && opts.getDoor?.(b.command) === 'one-way') {
        bad.push({ code: 'E_BARE_ONE_WAY', chord: canon, binding: b, message: canon }); continue;
      }
      let err: KeyConflict | undefined;
      for (const p of plats) {
        const seq = st.map((s) => expand(s, p));
        for (const prev of ok) {
          if (prev.b.command === null) continue;
          const ps = prev.st.map((s) => expand(s, p));
          const n = Math.min(seq.length, ps.length);
          if (!seq.slice(0, n).every((v, i) => v === ps[i]) || !whenMayOverlap(prev.b.when, b.when)) continue;
          if (ok.some((u) => u.b.command === null && u.rank > prev.rank && u.rank <= rank &&
              u.st.map((s) => expand(s, p)).join(' ') === ps.join(' ') && !sat([[prev.w.a, true], [u.w.a, false]]))) continue;
          if (seq.length === ps.length && prev.layer === layer) err = { code: 'E_DUPLICATE_CHORD', chord: canon, binding: b, existing: prev.b, platform: p, message: canon };
          else if (seq.length !== ps.length) err = { code: 'E_PREFIX_SHADOW', chord: canon, binding: b, existing: prev.b, platform: p, message: canon };
          if (err) break;
        }
        if (err) break;
      }
      if (err) { bad.push(err); continue; }
    }
    ok.push({ b, layer, rank, st, seq: st.map((s) => expand(s, active)), canon, w, single: isSingle(st[0]!) });
  }
  return { ok, bad };
}

export const validateBindings = (bindings: readonly KeyBinding[], opts: ValidateBindingsOptions = {}): readonly KeyConflict[] =>
  compile(bindings, opts.platforms?.[0] ?? 'other', { ...opts, platforms: opts.platforms ?? ['mac', 'other'] }).bad;

const ACT_R = new Set('button link menuitem menuitemcheckbox menuitemradio option tab switch checkbox radio slider treeitem'.split(' '));
const CMP_R = new Set('grid treegrid listbox tree tablist menu menubar toolbar radiogroup combobox'.split(' '));
const cell = <T>(init: T): { readonly s: SubscribableSignal<T>; set(v: T): void } => {
  let cur = init;
  const subs = new Set<(v: T) => void>();
  return {
    s: {
      get value() { return cur; },
      peek: () => cur,
      subscribe(fn) { subs.add(fn); return () => { subs.delete(fn); }; },
    },
    set(v) { if (!Object.is(cur, v)) { cur = v; for (const fn of [...subs]) fn(v); } },
  };
};

export function createKeyEngine(opts: KeyEngineOptions): KeyEngine {
  const [plat, now] = [opts.platform ?? detectPlatform(), opts.now ?? Date.now];
  let [baseMs, mult] = [typeof opts.chordTimeoutMs === 'number' ? opts.chordTimeoutMs : DEFAULT_CHORD_TIMEOUT_MS, 1];
  const preset = cell<KeymapPresetId>(opts.preset ?? 'minimal');
  const active = cell<ChordContinuation | null>(null);
  const singleOn = cell(opts.singleKeyPrefixesEnabled !== false);
  const timeout = cell<number | 'none'>(opts.chordTimeoutMs ?? DEFAULT_CHORD_TIMEOUT_MS);
  const gctx = new Map<ContextKey, ContextValue>();
  const dctx = new WeakMap<Element, Map<ContextKey, ContextValue>[]>();
  const groups: (readonly KeyBinding[])[] = [];
  const hydras = new Map<string, HydraSpec>([[RESIZE_HYDRA.id, RESIZE_HYDRA], ...Object.entries(opts.hydras ?? {})]);

  let [lmap, table, compAt, run]: [ReadonlyMap<string, string> | null, Row[], number, number] = [null, [], -1e9, 0];
  let [prefix, fT, fP, fS, hydra]: [string[], Element | null, string | null, Map<ContextKey, ContextValue> | null, HydraSpec | null] = [[], null, null, null, null];
  let timer: ReturnType<typeof setTimeout> | undefined;

  if (plat === 'mac' && typeof navigator !== 'undefined') {
    (navigator as Navigator & { keyboard?: { getLayoutMap?: () => Promise<ReadonlyMap<string, string>> } })
      .keyboard?.getLayoutMap?.().then((m) => { lmap ??= m; }, () => {});
  }

  const reset = (): void => { clearTimeout(timer); timer = undefined; prefix = []; fT = null; fP = null; fS = null; hydra = null; active.set(null); };
  const hydraMs = (sp: HydraSpec): number | 'none' =>
    sp.timeoutMs ?? (timeout.s.value === 'none' ? 'none' : Math.round(DEFAULT_HYDRA_TIMEOUT_MS * mult));
  const arm = (ms: number | 'none' = timeout.s.value): void => { clearTimeout(timer); if (ms !== 'none' && ms > 0) timer = setTimeout(reset, ms); };
  const rebuild = (next = preset.s.value): readonly KeyConflict[] => {
    const gd = opts.getDoor;
    const r = compile([...PRESETS[next], ...groups.flat()], plat, { platforms: [plat], ...(gd ? { getDoor: (c) => gd(c, null) } : {}) });
    table = r.ok; if (prefix.length) reset(); return r.bad;
  };

  const curEl = (): Element | null => (typeof document !== 'undefined' ? asEl(document.activeElement) : null);
  const lazyCtx = (raw: Element | null, hint: boolean): ((k: ContextKey) => ContextValue | undefined) => {
    const t = asEl(raw), doc = t?.ownerDocument ?? (typeof document !== 'undefined' ? document : null);
    const chain = getResponderChain(t), tag = t?.tagName.toLowerCase() ?? '';
    const m = new Map<ContextKey, ContextValue>([
      ['pane.kind', ''], ['pane.zoomed', false], ['view.id', ''], ['layout.tier', 'wide'],
      ['agent.driving', false], ['platform.mac', plat === 'mac'],
    ]);
    for (const [k, v] of gctx) m.set(k, v);
    for (const el of [...chain].reverse()) for (const p of dctx.get(el) ?? []) for (const [k, v] of p) m.set(k, v);
    const get = (k: ContextKey): ContextValue | undefined => {
      if (m.has(k)) return m.get(k);
      let v: ContextValue | undefined;
      if (k === 'focus.editable') v = isEditableElement(t);
      else if (k === 'focus.capture') v = isRovingTypeaheadActive(t) || chain.some((e) => (e.hasAttribute('data-focus-capture') && e.getAttribute('data-focus-capture') !== 'false') || e.getAttribute('role') === 'application');
      else if (k === 'focus.activatable') v = Boolean(t && !isEditableElement(t) && (tag === 'button' || tag === 'summary' || (tag === 'a' && t.hasAttribute('href')) || tag === 'input' || ACT_R.has(t.getAttribute('role') ?? '')));
      else if (k === 'focus.composite') v = chain.some((e) => CMP_R.has(e.getAttribute('role') ?? '') || e.hasAttribute('aria-activedescendant'));
      else if (k === 'focus.layer') v = getTopFocusLayer(doc ?? undefined);
      else if (k === 'text.selected') {
        const sel = doc?.defaultView?.getSelection?.(), ae = asEl(doc?.activeElement) as HTMLInputElement | null;
        const hasSel = Boolean(sel && !sel.isCollapsed && (hint ? (sel.rangeCount ?? 1) > 0 : sel.toString()));
        v = hasSel || Boolean(ae && /^(INPUT|TEXTAREA)$/.test(ae.tagName) && (ae.selectionEnd ?? 0) > (ae.selectionStart ?? 0));
      } else if (k === 'pane.count') v = doc ? doc.querySelectorAll('[data-pane-id]').length : 0;
      else if (k === 'overlay.open') v = hasOpenOverlay(doc ?? undefined);
      else if (k === 'sync.offline') v = typeof navigator !== 'undefined' && navigator.onLine === false;
      if (v !== undefined) m.set(k, v);
      return v;
    };
    return get;
  };
  const DYN_CTX: readonly ContextKey[] = ['focus.editable', 'focus.capture', 'focus.activatable', 'focus.composite', 'focus.layer', 'text.selected', 'pane.kind', 'pane.count', 'pane.zoomed', 'view.id', 'layout.tier', 'overlay.open', 'sync.offline', 'agent.driving', 'platform.mac'];
  const snap = (raw: Element | null): Map<ContextKey, ContextValue> => {
    const get = lazyCtx(raw, false), m = new Map<ContextKey, ContextValue>();
    for (const k of DYN_CTX) { const v = get(k); if (v !== undefined) m.set(k, v); }
    for (const [k, v] of gctx) m.set(k, v);
    for (const el of getResponderChain(asEl(raw)).reverse()) for (const p of dctx.get(el) ?? []) for (const [k, v] of p) m.set(k, v);
    return m;
  };

  const on = (e: Row, s: Map<ContextKey, ContextValue>): boolean => (!e.single || singleOn.s.value) && e.w.eval((k) => s.get(k));
  const muted = (e: Row, s: Map<ContextKey, ContextValue>): boolean =>
    table.some((u) => u.b.command === null && u.rank > e.rank && u.seq.join(' ') === e.seq.join(' ') && u.w.eval((k) => s.get(k)));
  const covers = (hi: Row, lo: Row, get: (k: ContextKey) => ContextValue | undefined): boolean =>
    !sat([[lo.w.a, true], [hi.w.a, false]]) || hi.w.eval(get);
  const showH = (sp: HydraSpec): void => {
    active.set({ prefix: [sp.title], mode: 'hydra', options: sp.heads.map((h) => ({ key: formatChord(h.key, plat), label: h.label, command: h.command, isGroup: false })) });
    arm(hydraMs(sp));
  };
  const enterHydra = (sp: HydraSpec, t = curEl()): void => {
    if (opts.signal.aborted) return;
    const el = asEl(t);
    reset(); hydra = sp; run++; fT = el; fP = resolvePaneId(el); showH(sp);
  };
  const cancelChord = (): boolean => Boolean((prefix.length || hydra) && (reset(), 1));

  rebuild();
  registerEscapePreemptor(cancelChord, opts.signal);

  const handleKeyDown = (ev: KeyboardEvent): boolean => {
    if (opts.signal.aborted || ev.defaultPrevented || ev.isComposing || ev.keyCode === 229) return false;
    if ((ev.key === 'Enter' || ev.key === 'Escape') && now() - compAt < 50) return false;
    const st = eventToStroke(ev, plat, lmap);
    if (!st) return false;
    if (hydra) {
      const sp = hydra;
      if (st === 'Escape' || st === 'Enter') { ev.preventDefault(); ev.stopImmediatePropagation?.(); reset(); return true; }
      const h = sp.heads.find((x) => { const ps = parseStroke(x.key); return ps && expand(ps, plat) === st; });
      if (h) {
        ev.preventDefault();
        const [target, paneId, id] = [fT?.isConnected ? fT : (asEl(ev.target) ?? curEl()), fP, run];
        if (h.exit) reset(); else showH(sp);
        opts.onDispatch({ command: h.command, ...(h.args ? { args: h.args } : {}), target, paneId, chord: h.key, coalesceKey: `hydra:${sp.id}:${id}:${h.command}`, coalesceWindowMs: HYDRA_COALESCE_MS });
        return true;
      }
      reset();
    }
    if (prefix.length && st === 'Escape') { ev.preventDefault(); ev.stopImmediatePropagation?.(); reset(); return true; }
    const rawT = asEl(ev.target) ?? curEl();
    const s = fS ?? snap(rawT);
    const plainEdit = s.get('focus.editable') === true && s.get('focus.capture') !== true;
    if ((ev.key === 'Dead' && plainEdit) || (!prefix.length && plainEdit && UNDO_KEYS[plat].has(st))) return false;

    const seq = [...prefix, st];
    const hits = table.filter((e) => e.b.command !== null && e.seq.length >= seq.length && seq.every((x, i) => e.seq[i] === x) && on(e, s) && !muted(e, s));
    const deep = hits.filter((e) => e.seq.length > seq.length);
    if (deep.length) {
      ev.preventDefault();
      if (!prefix.length) { fT = rawT; fP = resolvePaneId(rawT); fS = s; }
      prefix = seq;
      const mp = new Map<string, ChordContinuation['options'][number]>();
      for (const e of deep) {
        const [k, g, c] = [formatChord(e.st[seq.length]!.t, plat), e.seq.length > seq.length + 1, e.b.command!];
        mp.set(e.seq[seq.length]!, { key: k, isGroup: g || Boolean(mp.get(e.seq[seq.length]!)?.isGroup), label: g ? `${k}…` : (opts.getCommandTitle?.(c) ?? hydras.get(c)?.title ?? c), ...(!g ? { command: c } : {}) });
      }
      active.set({ prefix: seq.map((x) => formatChord(x, plat)), mode: 'prefix', options: Array.from(mp.values()) });
      arm();
      return true;
    }
    const leaf = hits[hits.length - 1];
    if (!leaf) { if (prefix.length) reset(); return false; }
    const [target, paneId, cmd] = [prefix.length ? fT : rawT, prefix.length ? fP : resolvePaneId(rawT), leaf.b.command!];
    if (leaf.st.length === 1 && isBare(leaf.st[0]!) && opts.getDoor?.(cmd, target) === 'one-way') {
      if (prefix.length) reset();
      return false;
    }
    ev.preventDefault();
    reset();
    const h = hydras.get(cmd);
    if (h) enterHydra(h, target);
    else opts.onDispatch({ command: cmd, ...(leaf.b.args ? { args: leaf.b.args } : {}), target, paneId, chord: leaf.canon });
    return true;
  };

  const tgt = opts.target === undefined ? (typeof window !== 'undefined' ? window : null) : opts.target;
  if (!opts.signal.aborted) {
    if (tgt) {
      const [onK, onC] = [(e: Event): void => { handleKeyDown(e as KeyboardEvent); }, (): void => { compAt = now(); }];
      tgt.addEventListener('keydown', onK); tgt.addEventListener('compositionend', onC, true); tgt.addEventListener('blur', reset);
      opts.signal.addEventListener('abort', () => {
        reset(); tgt.removeEventListener('keydown', onK); tgt.removeEventListener('compositionend', onC, true); tgt.removeEventListener('blur', reset);
      }, { once: true });
    } else {
      opts.signal.addEventListener('abort', reset, { once: true });
    }
  }

  return {
    preset: preset.s, activeChord: active.s, singleKeyPrefixesEnabled: singleOn.s, chordTimeoutMs: timeout.s,
    register(bs, { signal }) {
      if (signal.aborted) return [];
      groups.push(bs);
      signal.addEventListener('abort', () => { const i = groups.indexOf(bs); if (i >= 0) { groups.splice(i, 1); rebuild(); } }, { once: true });
      const own = new Set(bs);
      return rebuild().filter((c) => own.has(c.binding));
    },
    enterHydra,
    attachContext(el, vals, { signal }) {
      if (signal.aborted) return;
      const m = new Map(Object.entries(vals).filter(([k]) => okCtx(k)) as [ContextKey, ContextValue][]);
      const a = dctx.get(el) ?? []; a.push(m); dctx.set(el, a);
      signal.addEventListener('abort', () => { const i = a.indexOf(m); if (i >= 0) a.splice(i, 1); }, { once: true });
    },
    setContext(k, v) { if (okCtx(k)) { if (v === undefined) gctx.delete(k); else gctx.set(k, v); } },
    inspectKey(chord) {
      const [ps, s] = [parseChord(chord), snap(curEl())];
      if (!ps) return [];
      const key = ps.map((x) => expand(x, plat)).join(' ');
      const hits = table.filter((e) => e.seq.join(' ') === key);
      const win = [...hits].reverse().find((e) => (e.b.command === null ? e.w.eval((k) => s.get(k)) : on(e, s)));
      return hits.map((e): KeyInspection => {
        const live = e.b.command !== null && on(e, s);
        if (live && e === win) return { binding: e.b, active: true };
        const by = live && win ? `${win.b.command ?? 'unbound'} (${win.layer})` : e.single && !singleOn.s.value ? 'singleKeyPrefixesDisabled' : undefined;
        return { binding: e.b, active: false, ...(by ? { shadowedBy: by } : {}) };
      });
    },
    chordsFor(id) {
      const out: string[] = [];
      let get: ((k: ContextKey) => ContextValue | undefined) | null = null;
      const ctx = (k: ContextKey): ContextValue | undefined => (get ??= lazyCtx(curEl(), true))(k);
      for (const e of [...table].reverse()) {
        if (e.b.command !== id || (e.single && !singleOn.s.value) || out.includes(e.canon)) continue;
        const key = e.seq.join(' ');
        const shadowed = table.some((h) => h.rank > e.rank && h.seq.join(' ') === key &&
          (h.b.command === null || !h.single || singleOn.s.value) && covers(h, e, ctx));
        if (!shadowed) out.push(e.canon);
      }
      return out;
    },
    formatChord: (c) => formatChord(c, plat),
    setPreset(id) { const bad = rebuild(id); preset.set(id); return bad; },
    setSingleKeyPrefixesEnabled(v) { singleOn.set(v); if (!v && prefix.length) reset(); },
    setChordTimeout(ms) {
      mult = 1;
      timeout.set(ms === 'none' ? 'none' : (baseMs = Math.max(100, ms)));
      if (hydra) arm(hydraMs(hydra)); else if (prefix.length) arm();
    },
    setChordTimeoutMultiplier(m) {
      if (m === 'none') { timeout.set('none'); }
      else { mult = Math.min(10, Math.max(1, m)); timeout.set(Math.round(baseMs * mult)); }
      if (hydra) arm(hydraMs(hydra)); else if (prefix.length) arm();
    },
    setLayoutMap(m) { lmap = m; },
    cancelChord,
    evaluateWhen: (expr, t) => { const s = snap(t === undefined ? curEl() : t); return getW(expr).eval((k) => s.get(k)); },
    handleKeyDown,
  };
}
