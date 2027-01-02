// Interactive explorer for map.ts (`--explore`).
//
// The static map says what the code declares and `--live` says what renders at
// rest. Neither operates the app. This runner opens every route in headless
// Chrome, uses trusted input to operate every distinct control it can find
// (including those inside menus, dialogs, drawers, and tabs that only exist
// after an earlier step), and records what was really reached.
//
// Attribution is exact rather than name-based: UI sources are transpiled in
// memory with source maps, `document.createElement` / `addEventListener` record
// their call stacks, and each live element is traced to the `file:line` that
// created it. That also proves extraction: an interactive live element whose
// creation site is absent from map.json is reported as `unmapped`.
//
// Runs the real server on a throwaway, seeded Store (map_store_host.ts), so
// every request takes the product's own path and no real data can change. Runtime: Node.js >= 22.18 (native erasable TypeScript).

import {type ChildProcess, spawn} from 'node:child_process';
import {existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync} from 'node:fs';
import {SourceMap, type SourceMapPayload} from 'node:module';
import {basename, dirname, join, relative, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

import {
  allocPort,
  type CdpClient,
  type CraftTierAModule,
  escapeHtml,
  type ViewportSpec,
} from './map_cdp.ts';
import {
  type ActionEntry,
  cmpStr,
  loadTypeScript,
  type MapReport,
  type ModalEntry,
  toPosix,
  type ViewEntry,
} from './map_extract.ts';
import {buildGoldenStore, cleanOnExit, startStoreHost, type StoreHost} from './map_store_host.ts';

/** How far the explorer got with one statically extracted entry. */
export type ReachStatus = 'exercised' | 'seen' | 'unreached';

/** One trusted user input applied to a located element. */
export interface ExploreStep {
  readonly op: 'click' | 'type' | 'context' | 'chord' | 'command';
  readonly key: string;
  readonly nth: number;
  readonly label: string;
  readonly text?: string;
}

/** A possible defect observed while operating the app. */
export interface ExploreFinding {
  readonly code: FindingCode;
  readonly route: string;
  readonly viewport: string;
  readonly path: readonly string[];
  readonly detail: string;
  readonly source?: string;
  readonly screenshot?: string;
}

/** Stable finding categories emitted in explore.json. */
export type FindingCode =
  | 'route_failed'
  | 'page_error'
  | 'console_error'
  | 'failed_api'
  | 'dead_control'
  | 'covered_control'
  | 'overlay_ignores_escape'
  | 'missing_name'
  | 'text_leak'
  | 'horizontal_overflow'
  | 'step_failed';

/** Screenshot of a distinct state reached by the explorer. */
export interface ExploreShot {
  readonly file: string;
  readonly route: string;
  readonly viewport: string;
  readonly path: readonly string[];
}

/** Interactive element rendered by code the static map does not know. */
export interface UnmappedElement {
  readonly source: string;
  readonly tag: string;
  readonly label: string;
  readonly route: string;
  readonly frames: readonly string[];
}

/** Reach of one statically extracted view, modal, or action. */
export interface ReachItem {
  readonly id: string;
  readonly kind: 'view' | 'modal' | 'action';
  readonly subtype: string;
  readonly package: string;
  readonly location: string;
  readonly label: string;
  readonly status: ReachStatus;
}

/** Full interactive exploration report emitted as explore.json. */
export interface ExploreReport {
  readonly schema_version: 1;
  readonly viewports: readonly string[];
  readonly routes: readonly string[];
  readonly steps: number;
  readonly truncated: number;
  readonly summary: Record<string, {total: number; exercised: number; seen: number; unreached: number}>;
  readonly items: readonly ReachItem[];
  readonly unmapped: readonly UnmappedElement[];
  readonly findings: readonly ExploreFinding[];
  readonly shots: readonly ExploreShot[];
}

/** Options for one exploration run. */
export interface ExploreOptions {
  readonly repoRoot: string;
  readonly map: MapReport;
  readonly outDir: string;
  readonly impBin: string;
  readonly tscPath?: string;
  readonly filter?: string;
  readonly viewports: readonly ViewportSpec[];
  readonly scheme: 'dark' | 'light';
  readonly jobs?: number;
  readonly maxDepth?: number;
  readonly maxSteps?: number;
  readonly timeoutMs?: number;
}

interface RawElement {
  readonly key: string;
  readonly nth: number;
  readonly tag: string;
  readonly role: string;
  readonly label: string;
  readonly action: string;
  readonly stacks: readonly string[];
  /** The form component a rendered part belongs to, e.g. the `<imp-input>` of an `<input>`. */
  readonly host: {readonly tag: string; readonly stack: string; readonly action: string} | null;
  readonly typable: boolean;
  readonly expands: boolean;
  readonly hidden: boolean;
  readonly multiline: boolean;
  readonly disabled: boolean;
  readonly current: boolean;
  readonly context: boolean;
  readonly modal: boolean;
  readonly named: boolean;
  readonly external: boolean;
}

interface RawState {
  readonly url: string;
  readonly hash: string;
  readonly overlays: number;
  readonly elements: readonly RawElement[];
  readonly widgets: readonly string[];
  readonly aux: readonly string[];
  readonly tabs: readonly string[];
  readonly bars: readonly string[];
  readonly fired: readonly string[];
  readonly errors: ReadonlyArray<{readonly kind: string; readonly text: string}>;
  readonly leaks: readonly string[];
  readonly overflow: number;
  readonly effects: number;
}

interface Task {
  readonly route: string;
  readonly vp: ViewportSpec;
  readonly path: readonly ExploreStep[];
  readonly step: ExploreStep | null;
  readonly source?: string;
}

/** Detail panes need a concrete seeded id; page name -> query string. */
export const SEEDED_DETAIL_ROUTES: Readonly<Record<string, readonly string[]>> = {
  agents: ['agent=worker-1'],
  brief: ['item=decision:inbox:inb-dec-1'],
  chat: ['channel=main&thread=msg-1'],
  diff: ['change=git:HEAD~0'],
  quota: ['focus=openai:slot:codex'],
  tasks: ['task=task-1', 'task=task-21', 'tab=explore'],
  views: ['view_id=release-board', 'tab=dashboard'],
};

/** Builds the URL query of every page, alias, route, and seeded detail pane. */
export function buildExploreRoutes(
  views: readonly ViewEntry[],
  matrixParams: ReadonlyMap<string, string>,
): string[] {
  const out = new Set<string>();
  for (const v of views) {
    if (v.subtype === 'page') {
      const base = `view=${v.name}`;
      const p = matrixParams.get(v.name);
      out.add(p ? `${base}&${p}` : base);
      for (const d of SEEDED_DETAIL_ROUTES[v.name] ?? []) out.add(`${base}&${d}`);
    } else if (v.subtype === 'alias' || v.subtype === 'route') {
      out.add(`view=${v.name}`);
    }
  }
  return [...out];
}

/** Page prelude: stamps creation sites, wraps listeners, and neutralizes exits. */
export const EXPLORE_PRELUDE = `(() => {
  if (window.__impExplore) return;
  Error.stackTraceLimit = 16;
  const made = new WeakMap(), listeners = new WeakMap(), errors = [], fired = new Set();
  const X = window.__impExplore = {made, listeners, errors, fired, effects: 0, inFlight: 0};
  const grab = () => new Error();
  for (const m of ['createElement', 'createElementNS']) {
    const o = Document.prototype[m];
    Document.prototype[m] = function(...a) { const e = o.apply(this, a); made.set(e, grab()); return e; };
  }
  const oClone = Node.prototype.cloneNode;
  Node.prototype.cloneNode = function(deep) {
    const c = oClone.call(this, deep);
    const copy = (a, b) => {
      const s = made.get(a); if (s) made.set(b, s);
      if (deep) for (let i = 0; i < a.childNodes.length; i++) if (b.childNodes[i]) copy(a.childNodes[i], b.childNodes[i]);
    };
    copy(this, c); return c;
  };
  const oAdd = EventTarget.prototype.addEventListener, oRem = EventTarget.prototype.removeEventListener;
  const wraps = new WeakMap();
  const TRACK = new Set(['click','dblclick','submit','change','input','keydown','contextmenu']);
  EventTarget.prototype.addEventListener = function(type, fn, opts) {
    if (!fn || !(TRACK.has(type) || String(type).startsWith('imp-'))) return oAdd.call(this, type, fn, opts);
    if (this instanceof Element) {
      let s = listeners.get(this); if (!s) listeners.set(this, s = new Set()); s.add(type);
    }
    let w = wraps.get(fn);
    if (!w) {
      const sites = new Set();
      w = function(...a) {
        if (a[0] && a[0].isTrusted !== false || String(type).startsWith('imp-')) for (const s of w.sites) fired.add(s);
        return typeof fn === 'function' ? fn.apply(this, a) : fn.handleEvent(...a);
      };
      w.sites = sites; wraps.set(fn, w);
    }
    w.sites.add(grab().stack);
    return oAdd.call(this, type, w, opts);
  };
  EventTarget.prototype.removeEventListener = function(type, fn, opts) {
    oRem.call(this, type, fn, opts);
    const w = fn && wraps.get(fn); if (w) oRem.call(this, type, w, opts);
  };
  const note = (kind, v) => { if (errors.length < 50) errors.push({kind, text: String((v && v.stack) || v).slice(0, 600)}); };
  oAdd.call(window, 'error', (e) => { if (!/ResizeObserver loop/.test(e.message || '')) note('page_error', e.error || e.message || 'resource ' + (e.target && (e.target.src || e.target.href))); });
  oAdd.call(window, 'unhandledrejection', (e) => note('page_error', e.reason));
  const oErr = console.error;
  console.error = function(...a) { note('console_error', a.map((x) => (x && x.stack) || String(x)).join(' ')); return oErr.apply(this, a); };
  const oFetch = window.fetch;
  window.fetch = function(u, i) {
    const url = String((u && u.url) || u), stream = /\\/events|\\/stream/.test(url);
    if (!stream) X.effects++;
    if (!stream) X.inFlight++;
    return oFetch.apply(this, arguments).finally(() => { if (!stream) X.inFlight--; });
  };
  const bump = () => { X.effects++; };
  window.open = () => { bump(); return null; };
  window.print = bump;
  const oClick = HTMLElement.prototype.click;
  HTMLInputElement.prototype.click = function() { if (this.type === 'file') { bump(); return; } return oClick.call(this); };
  HTMLInputElement.prototype.showPicker = bump;
  for (const m of ['showOpenFilePicker', 'showSaveFilePicker', 'showDirectoryPicker']) if (m in window) window[m] = () => { bump(); return Promise.reject(new DOMException('Canceled', 'AbortError')); };
  if (navigator.clipboard) {
    navigator.clipboard.writeText = () => { bump(); return Promise.resolve(); };
    navigator.clipboard.write = () => { bump(); return Promise.resolve(); };
  }
  for (const m of ['pushState', 'replaceState']) { const o = history[m]; history[m] = function(...a) { if (m === 'pushState') bump(); return o.apply(this, a); }; }
  oAdd.call(window, 'click', (e) => {
    const a = e.composedPath().find((n) => n instanceof HTMLAnchorElement && n.href);
    if (a && (a.target === '_blank' || a.hasAttribute('download') || new URL(a.href).origin !== location.origin)) { bump(); e.preventDefault(); }
    for (const n of e.composedPath()) if (n instanceof HTMLInputElement && n.type === 'file') { bump(); e.preventDefault(); }
  }, true);
  window.speechSynthesis && (window.speechSynthesis.speak = bump);
})()`;

/** In-page library shared by state capture and step execution. */
export const EXPLORE_LIB = `(() => {
  const X = window.__impExplore;
  const TAGS = new Set(['imp-button','button','input','textarea','select','imp-select','imp-switch','imp-checkbox','summary','a','imp-chip']);
  const ROLES = new Set(['button','switch','checkbox','menuitem','menuitemcheckbox','menuitemradio','link','tab','combobox','slider','radio','option','treeitem']);
  const MODAL = new Set(['imp-modal','imp-dialog','dialog','imp-confirm-gate','imp-drawer','imp-sheet','imp-popover','imp-menu']);
  const MROLES = new Set(['dialog','alertdialog','menu']);
  const OVER = 'imp-menu[open],imp-popover[open],imp-select[open],imp-dialog[open],imp-confirm-gate[open],imp-sheet[open],imp-drawer[open],[data-state="open"][role="dialog"],[data-state="open"][role="menu"]';
  const all = [];
  X.walk = () => {
    all.length = 0;
    const go = (root) => { for (const el of root.querySelectorAll('*')) { all.push(el); if (el.shadowRoot) go(el.shadowRoot); } };
    go(document); return all;
  };
  X.vis = (el) => {
    if (el.checkVisibility && !el.checkVisibility({visibilityProperty: true, opacityProperty: false})) return false;
    const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0;
  };
  const txt = (s) => String(s || '').replace(/\\s+/g, ' ').trim();
  // innerText is empty while an offscreen content-visibility block is skipped.
  const skipped = (el) => Boolean(el.checkVisibility) && !el.checkVisibility({contentVisibilityAuto: true});
  X.label = (el) => {
    const by = txt((el.getAttribute('aria-labelledby') || '').split(/\\s+/).map((i) => i && document.getElementById(i) ? document.getElementById(i).textContent : '').join(' '));
    return txt(el.getAttribute('aria-label') || by || el.getAttribute('label') || el.innerText || (skipped(el) ? el.textContent : '') || el.getAttribute('placeholder') || el.getAttribute('title') ||
      (el.labels && el.labels[0] && el.labels[0].textContent)).slice(0, 80);
  };
  const isCtl = (el, tag, role) => (TAGS.has(tag) && !(tag === 'a' && !el.hasAttribute('href') && !role) && !(tag === 'input' && el.type === 'hidden')) || ROLES.has(role) || (Boolean(el.dataset.action) && !el.querySelector('[data-action]'));
  const up = (el) => el.parentElement || (el.getRootNode().host || null);
  X.controls = () => {
    const out = [], count = new Map();
    for (const el of X.walk()) {
      const tag = el.tagName.toLowerCase(), role = (el.getAttribute('role') || '').toLowerCase();
      const modal = MODAL.has(tag) || MROLES.has(role);
      const ctl = isCtl(el, tag, role);
      if (!modal && !ctl) continue;
      if (!X.vis(el) && !(modal && el.matches(OVER))) continue;
      if (modal && el.matches('imp-popover,imp-menu,imp-sheet,imp-drawer,imp-dialog,imp-modal,imp-confirm-gate') && !el.matches('[open]')) continue;
      // An inner <button> of a component is operated through its host.
      const host = ctl && !modal ? (() => { let p = up(el); for (let i = 0; p && i < 3; i++, p = up(p)) { const t = p.tagName.toLowerCase(); if (t.startsWith('imp-') && TAGS.has(t)) return p; } return null; })() : null;
      if (host) continue;
      const label = X.label(el);
      const norm = label.replace(/\\d+/g, '#');
      const key = [tag, role, el.dataset.action || '', el.dataset.part || '', el.dataset.testid || (norm ? '' : (el.id || '').replace(/[a-z0-9]*\\d[a-z0-9]*/gi, '#')), norm].join('|');
      const nth = count.get(key) || 0; count.set(key, nth + 1);
      out.push({el, key, nth, tag, role, label, modal});
    }
    return out;
  };
  const HOSTS = new Set(['imp-input','imp-textarea','imp-select','imp-switch','imp-checkbox','imp-disclosure','details','imp-tabs','imp-chip','imp-filter-box','imp-composer','imp-omnibox','imp-voice-recorder']);
  const stackOf = (el) => { const e = X.made.get(el); return e ? e.stack : ''; };
  X.capture = () => {
    const errors = X.errors.splice(0), fired = [...X.fired]; X.fired.clear();
    const leaks = new Set();
    const tw = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    while (tw.nextNode()) {
      const s = tw.currentNode.data;
      if (/\\bundefined\\b|\\bNaN\\b|\\[object \\w+\\]|^\\s*null\\s*$|Invalid Date/.test(s) && tw.currentNode.parentElement && !/^(SCRIPT|STYLE)$/.test(tw.currentNode.parentElement.tagName) && X.vis(tw.currentNode.parentElement)) leaks.add(txt(s).slice(0, 120));
    }
    const ctls = X.controls();
    const els = ctls.map(({el, key, nth, tag, role, label, modal}) => {
      const stacks = [];
      let p = el;
      for (let i = 0; p && i < 3; i++, p = up(p)) { const s = stackOf(p); if (s && (i === 0 || p.dataset.action)) stacks.push(s); }
      const field = el.matches('input,textarea,[contenteditable="true"]') ? el : null;
      const kind = field && field.tagName === 'INPUT' ? field.type : '';
      const disabled = el.hasAttribute('disabled') || el.getAttribute('aria-disabled') === 'true' || Boolean(el.closest('[inert]')) || Boolean(field && field.readOnly);
      let ctx = false; for (let q = el, i = 0; q && i < 8; i++, q = up(q)) if (X.listeners.get(q)?.has('contextmenu')) { ctx = true; break; }
      let host = null;
      for (let q = up(el), i = 0; q && i < 8 && !modal; i++, q = up(q)) if (HOSTS.has(q.tagName.toLowerCase())) { host = {tag: q.tagName.toLowerCase(), stack: stackOf(q), action: q.dataset.action || ''}; break; }
      return {key, nth, tag, role, label, modal, action: el.dataset.action || '', stacks, host,
        expands: el.hasAttribute('aria-expanded'), hidden: Boolean(el.closest('[aria-hidden="true"]')),
        typable: Boolean(field) && !/^(checkbox|radio|range|file|button|submit|color)$/.test(kind),
        multiline: Boolean(field && field.tagName === 'TEXTAREA'),
        disabled, context: ctx && !field,
        current: el.getAttribute('aria-selected') === 'true' || (el.dataset.active ?? 'false') !== 'false' || el.getAttribute('aria-pressed') === 'true' || el.getAttribute('aria-current') !== null && el.getAttribute('aria-current') !== 'false' || (role === 'radio' && el.getAttribute('aria-checked') === 'true') || (el.type === 'radio' && el.checked),
        named: Boolean(label || el.getAttribute('title') || el.closest('[aria-hidden="true"]')), external: tag === 'a' && Boolean(el.href) && new URL(el.href, location.href).origin !== location.origin};
    });
    const st = X.fingerprint();
    return {url: location.search, hash: st, overlays: [...document.querySelectorAll(OVER)].filter((e) => e.matches(':modal,:popover-open') || /fixed|absolute/.test(getComputedStyle(e).position)).length, elements: els, errors, fired,
      widgets: [...new Set(all.filter((e) => e.dataset && (e.dataset.widget || e.dataset.blockKind) && X.vis(e)).map((e) => e.dataset.widget || e.dataset.blockKind))],
      aux: [...new Set(all.filter((e) => e.dataset && e.dataset.auxPage && X.vis(e)).map((e) => e.dataset.auxPage))],
      bars: all.filter((e) => e.getAttribute('role') === 'tablist' && X.vis(e)).flatMap((e) => { const out = [stackOf(e)]; for (let q = up(e), i = 0; q && i < 4; i++, q = up(q)) if (q.tagName === 'IMP-TABS') out.push(stackOf(q)); return out; }).filter(Boolean),
      tabs: [...new Set(all.filter((e) => e.getAttribute('role') === 'tab' && X.vis(e)).flatMap((e) => [e.dataset.tabId || '', e.dataset.tab || '', e.dataset.id || '', txt(e.textContent)]).filter(Boolean))],
      leaks: [...leaks], overflow: Math.max(0, document.documentElement.scrollWidth - innerWidth), effects: X.effects};
  };
  X.fingerprint = (loose) => {
    // Loose prints ignore what the next step redoes anyway: scroll, focus, ages.
    let h = 5381; const add = (s) => { if (loose) s = s.replace(/\\b\\d+(?:\\.\\d+)?\\s?(?:ms|s|sec\\.?|m|min\\.?)(?= ago|\\b)/g, '#'); for (let i = 0; i < s.length; i++) h = ((h << 5) + h + s.charCodeAt(i)) | 0; };
    add(location.href);
    for (const el of X.walk()) {
      const n = el.tagName; if (n === 'SCRIPT' || n === 'STYLE' || n === 'LINK' || n === 'HEAD' || n === 'META') continue;
      if (!X.vis(el)) continue;
      if (loose && el.id === 'imp-wb-btn-back') continue;
      add(n); const at = [];
      for (const a of el.attributes) if (!/^(style|class|tabindex|data-imp-(hover|focus|press|sticky).*)$/.test(a.name) && !(loose && /^(aria-describedby|aria-activedescendant|data-cursor|data-composer-.*)$/.test(a.name))) at.push(a.name + '=' + a.value);
      for (const v of loose ? at.sort() : at) add(v);
      if (!loose && el.scrollTop) add('s' + Math.round(el.scrollTop));
      if ('value' in el && typeof el.value === 'string') add(el.value);
      if ('checked' in el) add(String(el.checked));
      for (const c of el.childNodes) if (c.nodeType === 3) add(c.data);
    }
    let a = document.activeElement; while (a && a.shadowRoot && a.shadowRoot.activeElement) a = a.shadowRoot.activeElement;
    if (!loose && a && (a.isContentEditable || a.matches('input,textarea'))) add('F' + (a.id || a.className));
    // A skip link's whole effect is to move focus into the region it names.
    const skip = loose ? null : document.querySelector('[data-part="skip-link"][href^="#"]');
    const to = skip && document.getElementById(skip.getAttribute('href').slice(1));
    if (to && to.contains(document.activeElement)) add('M');
    return String(h);
  };
  X.locate = async (key, nth) => {
    let at = null;
    for (const end = performance.now() + 1500;;) {
      at = await X.find(key, nth);
      if (at && !at.cover || performance.now() > end) return at;
      await new Promise((r) => setTimeout(r, 100));
    }
  };
  X.find = async (key, nth) => {
    const hit = X.controls().find((c) => c.key === key && c.nth === nth) || X.controls().find((c) => c.key === key);
    if (!hit) return null;
    const el = hit.el;
    el.scrollIntoView({block: 'center', inline: 'center', behavior: 'instant'});
    await new Promise((r) => setTimeout(r, 30));
    const r = el.getBoundingClientRect();
    const pts = [[.5,.5],[.25,.5],[.75,.5],[.5,.25],[.5,.75],[.1,.5],[.9,.5]].map(([a, b]) => [r.left + r.width * a, r.top + r.height * b]);
    const deep = (x, y) => { let n = document.elementFromPoint(x, y); while (n && n.shadowRoot) { const m = n.shadowRoot.elementFromPoint(x, y); if (!m || m === n) break; n = m; } return n; };
    const owns = (n) => { for (let q = n; q; q = up(q)) if (q === el) return true; return false; };
    let cover = '';
    for (const [x, y] of pts) {
      if (x < 0 || y < 0 || x >= innerWidth || y >= innerHeight) continue;
      const n = deep(x, y);
      if (n && (owns(n) || el.labels && [...el.labels].some((l) => l.contains(n)))) return {x, y, cover: ''};
      if (n && !cover) cover = n.tagName.toLowerCase() + '.' + [...n.classList].join('.');
    }
    const inside = pts.find(([x, y]) => x >= 0 && y >= 0 && x < innerWidth && y < innerHeight);
    return {x: inside ? inside[0] : -1, y: inside ? inside[1] : -1, cover: cover || 'outside the viewport'};
  };
  X.settle = async (max) => {
    let last = performance.now(); const t0 = last;
    const mo = new MutationObserver(() => { last = performance.now(); });
    mo.observe(document, {childList: true, subtree: true, attributes: true, characterData: true});
    while (performance.now() - t0 < max) {
      await new Promise((r) => setTimeout(r, 25));
      if (X.inFlight <= 0 && performance.now() - last > 110 && performance.now() - t0 > 140) break;
    }
    mo.disconnect();
  };
})()`;

/** Transpiles UI sources on demand and resolves stack frames to `file:line`. */
export class SourceTracer {
  private readonly cache = new Map<string, string | null>();
  private readonly maps = new Map<string, {readonly rel: string; readonly map: SourceMap}>();
  private readonly repoRoot: string;
  private readonly ts: TranspileApi;

  constructor(repoRoot: string, ts: TranspileApi) {
    this.repoRoot = repoRoot;
    this.ts = ts;
  }

  /** Replacement for `<dir>/dist/<name>.js` built from `<dir>/<name>.ts`. */
  sourceJs(distFile: string, urlPath: string): string | null {
    const hit = this.cache.get(distFile);
    if (hit !== undefined) return hit;
    const m = /^(.*)\/dist\/(.+)\.js$/.exec(toPosix(distFile));
    const src = m ? `${m[1]}/${m[2]}.ts` : '';
    if (!src || !existsSync(src)) {
      this.cache.set(distFile, null);
      return null;
    }
    const out = this.ts.transpileModule(readFileSync(src, 'utf8'), {
      fileName: src,
      compilerOptions: {target: 9, module: 7, sourceMap: true, isolatedModules: true},
    });
    // Match build_frontend.sh, which appends `.js` to extensionless imports;
    // otherwise one module would load under two URLs.
    const js = out.outputText.replace(
      /(\bfrom\s*|\bimport\s*\(?\s*)(['"])((?:\.{1,2}|@imp\/(?:core|components|theme))\/[^'"\n]+?)\2/g,
      (all, pre: string, q: string, spec: string) =>
        /\.(?:js|mjs|css|json)$/.test(spec) ? all : `${pre}${q}${spec}.js${q}`,
    );
    this.cache.set(distFile, js);
    if (out.sourceMapText) {
      this.maps.set(urlPath.replace(/\?.*$/, ''), {
        rel: toPosix(relative(this.repoRoot, src)),
        map: new SourceMap(JSON.parse(out.sourceMapText) as SourceMapPayload),
      });
    }
    return js;
  }

  /** Maps a raw V8 stack to repo-relative `file:line` frames, innermost first. */
  frames(stack: string): string[] {
    const out: string[] = [];
    for (const m of stack.matchAll(/https?:\/\/[^/]+(\/[^\s)?]+\.js)[^\s):]*:(\d+):(\d+)/g)) {
      const src = this.maps.get(m[1]!);
      if (!src) continue;
      const e = src.map.findEntry(Number(m[2]) - 1, Number(m[3]) - 1);
      if ('originalLine' in e) out.push(`${src.rel}:${e.originalLine + 1}`);
    }
    return out;
  }
}

interface TranspileApi {
  transpileModule(
    src: string,
    opts: {fileName: string; compilerOptions: Record<string, unknown>},
  ): {outputText: string; sourceMapText?: string};
}

/** Index from `file:line` to static entries created there. */
export function buildSiteIndex(
  map: MapReport,
): ReadonlyMap<string, ReadonlyArray<ActionEntry | ModalEntry | ViewEntry>> {
  const idx = new Map<string, Array<ActionEntry | ModalEntry | ViewEntry>>();
  for (const e of [...map.actions, ...map.modals, ...map.views]) {
    const k = `${e.file}:${e.line}`;
    const list = idx.get(k) ?? [];
    list.push(e);
    idx.set(k, list);
  }
  return idx;
}

/**
 * Resolves creation-site frames to static entries: the innermost frame holding
 * a compatible entry wins, and same-file entries naming the same `data-action`
 * cover controls whose action is assigned away from their creation line.
 */
export function attributeFrames(
  frames: readonly string[],
  el: {readonly tag: string; readonly action: string; readonly modal: boolean},
  sites: ReadonlyMap<string, ReadonlyArray<ActionEntry | ModalEntry | ViewEntry>>,
  actions: readonly ActionEntry[],
): string[] {
  const hits = new Set<string>();
  const names = (e: ActionEntry): boolean =>
    e.action_name === el.action || Boolean(e.action_variants?.includes(el.action));
  for (const f of frames) {
    const here = (sites.get(f) ?? []).filter((e) =>
      e.kind === 'action'
        ? e.subtype === 'control' && (!e.tag || e.tag === el.tag)
        : e.kind === 'modal' ? e.tag === el.tag : e.subtype === 'tab_bar',
    );
    // A helper may build the action name from its argument, so a name mismatch
    // only matters when another entry on the line does match.
    const exact = here.filter((e) => e.kind !== 'action' || !el.action || !e.action_name || names(e));
    const at = exact.length > 0 ? exact : here;
    if (at.length > 0) {
      for (const e of at) hits.add(e.id);
      break;
    }
  }
  if (el.action) {
    const files = new Set(frames.map((f) => f.replace(/:\d+$/, '')));
    for (const a of actions) {
      if (a.subtype === 'control' && names(a) && files.has(a.file)) hits.add(a.id);
    }
  }
  return [...hits];
}

const CHORD_KEYS: Record<string, {key: string; code: string; vk: number}> = {
  ArrowUp: {key: 'ArrowUp', code: 'ArrowUp', vk: 38},
  BracketLeft: {key: '[', code: 'BracketLeft', vk: 219},
  '[': {key: '[', code: 'BracketLeft', vk: 219},
  ']': {key: ']', code: 'BracketRight', vk: 221},
  '/': {key: '/', code: 'Slash', vk: 191},
  Comma: {key: ',', code: 'Comma', vk: 188},
  Period: {key: '.', code: 'Period', vk: 190},
  Slash: {key: '/', code: 'Slash', vk: 191},
  Escape: {key: 'Escape', code: 'Escape', vk: 27},
  Enter: {key: 'Enter', code: 'Enter', vk: 13},
};

async function pressChord(cdp: CdpClient, chord: string): Promise<void> {
  for (const part of chord.split(/\s+/)) {
    const toks = part.split('+');
    const last = toks.pop() || '+';
    let modifiers = 0;
    for (const t of toks) {
      if (t === 'Mod' || t === 'Ctrl') modifiers |= 2;
      else if (t === 'Alt') modifiers |= 1;
      else if (t === 'Shift') modifiers |= 8;
      else if (t === 'Meta') modifiers |= 4;
    }
    const k = CHORD_KEYS[last] ?? {
      key: modifiers & 8 ? last.toUpperCase() : last,
      code: /^[a-z]$/i.test(last) ? `Key${last.toUpperCase()}` : /^\d$/.test(last) ? `Digit${last}` : last,
      vk: last.length === 1 ? last.toUpperCase().charCodeAt(0) : 0,
    };
    const base = {modifiers, key: k.key, code: k.code, windowsVirtualKeyCode: k.vk};
    await cdp.send('Input.dispatchKeyEvent', {
      ...base,
      type: 'keyDown',
      ...(modifiers & 7 || k.key.length !== 1 ? {} : {text: k.key}),
    });
    await cdp.send('Input.dispatchKeyEvent', {...base, type: 'keyUp'});
  }
}

function stepText(s: ExploreStep): string {
  const verb = {click: 'click', type: 'type', context: 'right-click', chord: 'press', command: 'run'}[s.op];
  return s.op === 'type' ? `type "${s.text ?? ''}" in ${s.label}` : `${verb} ${s.label}`;
}

/** Operates the whole UI and reports reach, findings, and screenshots. */
export async function runExplore(opts: ExploreOptions): Promise<ExploreReport> {
  const repoRoot = resolve(opts.repoRoot);
  const craft = (await import(
    pathToFileURL(join(repoRoot, 'clients', 'web', 'tests', 'craft_tier_a.ts')).href
  )) as CraftTierAModule;
  const chromeBin = craft.findChromeBin();
  if (!chromeBin) {
    throw new Error('Headless Chrome/Chromium binary not found (set IMP_CHROME_BIN or CHROME_BIN)');
  }
  const ts = loadTypeScript(repoRoot, opts.tscPath) as unknown as TranspileApi;
  const tracer = new SourceTracer(repoRoot, ts);
  const sites = buildSiteIndex(opts.map);
  const jobs = Math.max(1, opts.jobs ?? 4);
  const maxDepth = opts.maxDepth ?? 4;
  const maxSteps = opts.maxSteps ?? 4000;
  const timeoutMs = opts.timeoutMs ?? 15_000;
  mkdirSync(opts.outDir, {recursive: true});

  const matrix = JSON.parse(
    readFileSync(join(repoRoot, 'tools', 'verify', 'visual_matrix.json'), 'utf8'),
  ) as {views: Array<{page: string; detail?: boolean; params?: Record<string, string>}>};
  const matrixParams = new Map(
    matrix.views
      .filter((v) => !v.detail && v.params && Object.keys(v.params).length > 0)
      .map((v) => [v.page, new URLSearchParams(v.params).toString()]),
  );
  const filterTerms = (opts.filter ?? '').split(',').map((t) => t.trim()).filter(Boolean);
  const routes = buildExploreRoutes(opts.map.views, matrixParams).filter(
    (r) => filterTerms.length === 0 || filterTerms.some((t) => r.includes(t)),
  );

  const golden = await buildGoldenStore(repoRoot, opts.impBin, craft.resolveTmpParent());
  const seedMod = (await import(
    pathToFileURL(join(repoRoot, 'tools', 'verify', 'visual_matrix_seed.mjs')).href
  )) as {buildDeterministicClockScript(epochMs: number): string};
  const clockScript = seedMod.buildDeterministicClockScript(golden.now + 30_000);

  const reach = new Map<string, ReachStatus>();
  const mark = (id: string, s: 'seen' | 'exercised'): void => {
    if (s === 'exercised' || !reach.has(id)) reach.set(id, s);
  };
  const findings = new Map<string, ExploreFinding>();
  const unmapped = new Map<string, UnmappedElement>();
  const shots: ExploreShot[] = [];
  const attributed = new Map<string, {ids: string[]; site: string}>();
  let steps = 0;
  let truncated = 0;

  // Breadth-first queue; tasks sharing a base state are batched per worker.
  const queue: Task[] = [];
  const scheduled = new Map<string, number>();
  const perBase = new Map<string, number>();
  for (const vp of opts.viewports) {
    for (const route of routes) queue.push({route, vp, path: [], step: null});
  }
  // Shortcuts and commands run on the page of the package that declares them.
  const pageOf = (a: ActionEntry): string => {
    const own = opts.map.views.filter((v) => v.subtype === 'page' && v.package === a.package);
    const page = own.find((v) => a.action_name?.includes(v.name)) ?? own[0];
    const name = page?.name ?? 'tasks';
    return `view=${name}${a.package === 'diff' ? '&change=git:HEAD~0' : ''}`;
  };
  for (const a of opts.map.actions) {
    const vp = opts.viewports[0];
    if (!vp || vp.mobile) continue;
    // Opening a page has no effect from that page, so try each from another too.
    const own = pageOf(a);
    for (const route of [own, own === 'view=settings' ? 'view=tasks' : 'view=settings']) {
      if (filterTerms.length > 0 && !filterTerms.some((t) => route.includes(t))) continue;
      if (a.subtype === 'shortcut' && a.chord) {
        queue.push({route, vp, path: [], step: {op: 'chord', key: '', nth: 0, label: a.chord, text: a.id}});
      } else if (a.subtype === 'command') {
        queue.push({route, vp, path: [], step: {op: 'command', key: '', nth: 0, label: a.action_name ?? a.label, text: a.id}});
      }
    }
  }

  const resolveEl = (el: RawElement): {ids: string[]; site: string} => {
    const cacheKey = `${el.tag}|${el.action}|${el.stacks.join('\n')}|${el.host?.stack ?? ''}`;
    const hit = attributed.get(cacheKey);
    if (hit) return hit;
    const ids = new Set<string>();
    let site = '';
    for (const s of el.stacks) {
      const fr = tracer.frames(s);
      if (!site && fr[0]) site = fr[0];
      for (const id of attributeFrames(fr, el, sites, opts.map.actions)) ids.add(id);
    }
    if (el.host) for (const id of attributeFrames(tracer.frames(el.host.stack), {tag: el.host.tag, action: el.host.action, modal: false}, sites, opts.map.actions)) ids.add(id);
    const res = {ids: [...ids], site};
    attributed.set(cacheKey, res);
    return res;
  };

  const addFinding = (f: ExploreFinding): void => {
    const k = `${f.code}|${f.viewport}|${f.source ?? ''}|${f.detail.replace(/\d+/g, '#').slice(0, 160)}`;
    if (!findings.has(k)) findings.set(k, f);
  };

  /** Credits a state and schedules every control not operated before. */
  const absorb = (task: Task, path: readonly ExploreStep[], st: RawState): number => {
    const where = {route: task.route, viewport: task.vp.name, path: path.map(stepText)};
    for (const v of opts.map.views) {
      if (
        ((v.subtype === 'block' || v.subtype === 'detail_view') && st.widgets.includes(v.widget ?? v.name)) ||
        (v.subtype === 'aux_view' && st.aux.includes(v.parent_page ?? ''))
      ) {
        mark(v.id, 'exercised');
      } else if (v.subtype === 'tab' && st.tabs.some((t) => t === v.name || t === v.label)) {
        mark(v.id, 'seen');
      }
    }
    for (const stack of st.bars) {
      for (const f of tracer.frames(stack)) {
        for (const e of sites.get(f) ?? []) if (e.kind === 'view' && e.subtype === 'tab_bar') mark(e.id, 'exercised');
      }
    }
    for (const stack of st.fired) {
      const fr = tracer.frames(stack)[0];
      for (const e of (fr && sites.get(fr)) || []) {
        if (e.kind === 'action' && e.subtype === 'event_binding') mark(e.id, 'exercised');
      }
    }
    for (const e of st.errors) addFinding({code: e.kind as FindingCode, ...where, detail: e.text});
    for (const l of st.leaks) addFinding({code: 'text_leak', ...where, detail: l});
    if (st.overflow > 1) {
      addFinding({code: 'horizontal_overflow', ...where, detail: `page is ${st.overflow}px too wide`});
    }
    let fresh = 0;
    for (const el of st.elements) {
      const {ids, site} = resolveEl(el);
      for (const id of ids) mark(id, 'seen');
      // A control without any source line would otherwise vanish from the report.
      if (ids.length === 0 && !el.modal && !/\/components\//.test(site)) {
        const k = `${site || `untraced ${el.key}`}|${el.tag}`;
        if (!unmapped.has(k)) unmapped.set(k, {source: site || 'untraced', tag: el.tag, label: el.label, route: task.route, frames: el.stacks.flatMap((x) => tracer.frames(x)).slice(0, 4)});
      }
      if (!el.modal && !el.named) {
        addFinding({code: 'missing_name', ...where, detail: `${el.tag} ${el.action || el.role}`, source: site});
      }
      if (el.modal || el.disabled || el.hidden) continue;
      const base = `${task.vp.name}|${ids.join(',') || el.key}|${el.tag}|${el.role}|${el.action}`;
      const sig = `${base}|${el.key}`;
      if (scheduled.has(sig)) continue;
      // List rows repeat one behavior; menus and tabs differ by label.
      const cap = el.expands || el.role === 'tab' ? 16 : el.action || el.role === 'option' ? 3 : 10;
      const n = perBase.get(base) ?? 0;
      if (n >= cap) continue;
      if (path.length >= maxDepth) {
        truncated += 1;
        continue;
      }
      scheduled.set(sig, 1);
      perBase.set(base, n + 1);
      fresh += 1;
      const mk = (op: ExploreStep['op'], text?: string): Task => ({
        route: task.route,
        vp: task.vp,
        path,
        step: {op, key: el.key, nth: el.nth, label: el.label || el.action || el.tag, ...(text !== undefined ? {text} : {})},
        ...(site ? {source: site} : {}),
      });
      if (el.typable) {
        queue.push(mk('type', 'test'));
        if (el.multiline) for (const t of ['/', '>', '@', '#', '?']) queue.push(mk('type', t));
      } else {
        queue.push(mk('click'));
      }
      if (el.context && n === 0) queue.push(mk('context'));
    }
    return fresh;
  };

  const worker = async (): Promise<void> => {
    let host: StoreHost | null = null;
    let chrome: ChildProcess | null = null;
    let profile = '';
    let cdp: CdpClient | null = null;
    let pendingApi: string[] = [];
    try {
      host = await startStoreHost(repoRoot, opts.impBin, craft.resolveTmpParent(), golden, {
        sourceJs: (f, u) => tracer.sourceJs(f, u),
        onApi: (method, path, status) => {
          if (status >= 400) pendingApi.push(`${method} ${path.replace(/[0-9a-f]{32,}/g, '<sha>')} returned ${status}`);
        },
      }, clockScript);
      const port = await allocPort();
      profile = mkdtempSync(join(craft.resolveTmpParent(), 'imp-map-explore-'));
      chrome = spawn(
        chromeBin,
        [
          '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
          '--force-prefers-reduced-motion',
          // Cached pages keep their event streams open until no connection is left.
          '--disable-features=BackForwardCache',
          `--remote-debugging-port=${port}`, `--user-data-dir=${profile}`, 'about:blank',
        ],
        {stdio: 'ignore'},
      );
      cleanOnExit({proc: chrome, dir: profile});
      let ws = '';
      for (let i = 0; i < 300 && !ws; i += 1) {
        try {
          const list = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()) as Array<{
            type: string;
            webSocketDebuggerUrl?: string;
          }>;
          ws = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
        } catch {
          // Wait for DevTools listener.
        }
        if (!ws) await new Promise((r) => setTimeout(r, 50));
      }
      if (!ws) throw new Error('Timed out waiting for Chrome DevTools WebSocket');
      cdp = await craft.connectCdp(ws);
      const c = cdp;
      const h = host;
      await c.send('Page.enable');
      await c.send('Emulation.setFocusEmulationEnabled', {enabled: true});
      if (h.timezone) await c.send('Emulation.setTimezoneOverride', {timezoneId: h.timezone});
      if (h.clockScript) await c.send('Page.addScriptToEvaluateOnNewDocument', {source: h.clockScript});
      await c.send('Page.addScriptToEvaluateOnNewDocument', {source: EXPLORE_PRELUDE});
      await c.setMedia([
        {name: 'prefers-color-scheme', value: opts.scheme},
        {name: 'prefers-reduced-motion', value: 'reduce'},
      ]);

      // A control may reload the app at any point; wait for it and re-attach.
      let reloads = 0;
      const reattach = async (): Promise<void> => {
        reloads += 1;
        for (let i = 0; i < 40; i += 1) {
          await new Promise((r) => setTimeout(r, 200));
          if (await c.eval<boolean>('Boolean(window.__impWorkbench && document.readyState === "complete")').catch(() => false)) break;
        }
        await c.eval(EXPLORE_LIB);
        await c.eval('window.__impExplore.settle(2500)');
      };
      const settle = (ms = 1500): Promise<void> => c.eval<void>(`window.__impExplore.settle(${ms})`).catch(reattach);
      const capture = (): Promise<RawState> => c.eval('window.__impExplore.capture()');
      let sized = '';
      const open = async (route: string, vp: ViewportSpec): Promise<void> => {
        const t0 = performance.now();
        spent.opens += 1;
        if (h.dirty()) {
          spent.resets += 1;
          await c.send('Page.navigate', {url: 'about:blank'});
          await h.reset();
        }
        spent.reset += performance.now() - t0;
        const t1 = performance.now();
        if (sized !== vp.name) {
          // Both persist across navigations, and Chrome can stall when they are
          // repeated in the middle of one.
          await c.send('Emulation.setDeviceMetricsOverride', {
            width: vp.width, height: vp.height, deviceScaleFactor: 1, mobile: vp.mobile,
          });
          await c.send('Emulation.setTouchEmulationEnabled', {enabled: vp.mobile});
          sized = vp.name;
        }
        await c.send('Page.navigate', {url: 'about:blank'});
        await c.send('Storage.clearDataForOrigin', {origin: h.origin, storageTypes: 'all'});
        await c.send('Page.navigate', {url: `${h.origin}/?${route}`});
        const end = performance.now() + timeoutMs;
        for (;;) {
          const ok = await c
            .eval<boolean>(
              `Boolean(window.__impWorkbench && [...document.querySelectorAll('[data-wb-view]')].some((n) => !n.hidden && n.querySelector('button,input,imp-button,a,imp-frame,iframe,[role]')))`,
            )
            .catch(() => false);
          if (ok) break;
          if (performance.now() > end) throw new Error(`Timed out opening ?${route}`);
          await new Promise((r) => setTimeout(r, 40));
        }
        await c.eval(EXPLORE_LIB);
        await settle(2500);
        // Wait out first-load placeholders so they are not taken for content.
        await c.eval(`(async () => { const X = window.__impExplore; for (const end = performance.now() + 3000; performance.now() < end;) { if (![...document.querySelectorAll('imp-skeleton,imp-spinner,[aria-busy="true"],[data-state="skeleton"],[data-load-state="skeleton"]')].some(X.vis)) break; await new Promise((r) => setTimeout(r, 60)); } await X.settle(600); })()`);
        spent.load += performance.now() - t1;
      };
      let coveredBy = '';
      const perform = async (s: ExploreStep, mobile: boolean): Promise<string> => {
        if (s.op === 'chord') {
          await c.eval('document.activeElement?.blur?.()');
          await pressChord(c, s.label);
          return '';
        }
        if (s.op === 'command') {
          const known = await c.eval<boolean>(
            `(() => { void Promise.resolve(window.__impWorkbench.dispatcher.dispatch(${JSON.stringify(s.label)})).catch((e) => console.error(e)); return true; })()`,
          );
          return known ? '' : 'missing';
        }
        const at = await c.eval<{x: number; y: number; cover: string} | null>(
          `window.__impExplore.locate(${JSON.stringify(s.key)}, ${s.nth})`,
        );
        if (!at) return 'missing';
        if (at.cover && /^skip to/i.test(s.label)) {
          // Skip links only surface on focus, for keyboard users.
          await c.eval(`(() => { const X = window.__impExplore; (X.controls().find((n) => n.key === ${JSON.stringify(s.key)}))?.el.focus(); })()`);
          await pressChord(c, 'Enter');
          return '';
        }
        coveredBy = '';
        let hit = at;
        if (at.cover && at.x >= 0 && !mobile) {
          // Row actions may only surface while the pointer is over the row.
          await c.send('Input.dispatchMouseEvent', {type: 'mouseMoved', x: at.x, y: at.y});
          await settle(500);
          hit = (await c.eval<typeof at>(`window.__impExplore.locate(${JSON.stringify(s.key)}, ${s.nth})`)) ?? at;
        }
        if (hit.cover && hit.x < 0) return `covered by ${hit.cover}`;
        // Press anyway, as a person would: a cover that forwards the press is fine.
        coveredBy = hit.cover;
        if (s.key.split('|')[1] === 'slider') {
          await c.eval(`(() => { const X = window.__impExplore; (X.controls().find((n) => n.key === ${JSON.stringify(s.key)}))?.el.focus(); })()`);
          await pressChord(c, 'ArrowUp');
          return '';
        }
        const {x, y} = hit;
        if (mobile && s.op !== 'context') {
          await c.send('Input.dispatchTouchEvent', {type: 'touchStart', touchPoints: [{x, y}]});
          await c.send('Input.dispatchTouchEvent', {type: 'touchEnd', touchPoints: []});
        } else {
          const button = s.op === 'context' ? 'right' : 'left';
          await c.send('Input.dispatchMouseEvent', {type: 'mouseMoved', x, y});
          await c.send('Input.dispatchMouseEvent', {type: 'mousePressed', x, y, button, clickCount: 1});
          await c.send('Input.dispatchMouseEvent', {type: 'mouseReleased', x, y, button, clickCount: 1});
        }
        if (s.op === 'type') await c.send('Input.insertText', {text: s.text ?? ''});
        return '';
      };
      const shoot = async (task: Task, path: readonly ExploreStep[]): Promise<string> => {
        const file = `state-${String(shots.length + 1).padStart(4, '0')}.jpg`;
        shots.push({file, route: task.route, viewport: task.vp.name, path: path.map(stepText)});
        const res = await c.send<{data: string}>('Page.captureScreenshot', {format: 'jpeg', quality: 70});
        writeFileSync(join(opts.outDir, file), new Uint8Array(Buffer.from(res.data, 'base64')));
        return file;
      };

      let current = '';
      let baseHash = '';
      const runTask = async (task: Task): Promise<void> => {
        const where = {route: task.route, viewport: task.vp.name};
        const baseKey = JSON.stringify([task.route, task.vp.name, task.path]);
        pendingApi = [];
        const drainApi = (path: readonly ExploreStep[]): void => {
          for (const a of pendingApi.splice(0)) {
            addFinding({code: 'failed_api', ...where, path: path.map(stepText), detail: a});
          }
        };
        const fresh0 = current !== baseKey;
        if (fresh0) {
          current = '';
          await open(task.route, task.vp);
          for (const s of task.path) {
            const err = await perform(s, task.vp.mobile);
            if (err) throw new Error(`replaying "${stepText(s)}": ${err}`);
            await settle();
          }
          current = baseKey;
          baseHash = await c.eval<string>('window.__impExplore.fingerprint(true)');
        }
        if (!task.step) {
          const st = await capture();
          const view = opts.map.views.find((v) => task.route.startsWith(`view=${v.name}`) && v.subtype !== 'tab');
          if (view) mark(view.id, 'exercised');
          absorb(task, [], st);
          drainApi([]);
          await shoot(task, []);
          return;
        }
        const s = task.step;
        const path = [...task.path, s];
        // Hover first so tooltips and hover cards are not mistaken for an effect.
        if (s.op === 'click' && !task.vp.mobile) {
          const at = await c.eval<{x: number; y: number; cover: string} | null>(
            `window.__impExplore.locate(${JSON.stringify(s.key)}, ${s.nth})`,
          );
          if (at && !at.cover) {
            await c.send('Input.dispatchMouseEvent', {type: 'mouseMoved', x: at.x, y: at.y});
            await settle(700);
          }
        }
        const before = await capture();
        const beforeUrl = await c.eval<string>('location.href');
        const beforeLen = await c.eval<number>('history.length');
        const target = before.elements.find((e) => e.key === s.key && e.nth === s.nth);
        absorb(task, task.path, {...before, elements: before.elements.filter((e) => e.modal)});
        const err = await perform(s, task.vp.mobile);
        if (err) {
          if (!fresh0) throw new Error(err);
          addFinding({
            code: err === 'missing' ? 'step_failed' : 'covered_control',
            ...where, path: path.map(stepText), detail: `${s.label}: ${err}`,
            ...(task.source ? {source: task.source} : {}),
            screenshot: await shoot(task, [...task.path, {...s, label: `${s.label} (${err})`}]),
          });
          return;
        }
        steps += 1;
        if (steps % 50 === 0) process.stderr.write(`explore: ${Math.round((performance.now() - began) / 1000)}s, ${steps} steps, ${queue.length} queued, ${shots.length} states, ${spent.opens} loads (${Math.round(spent.load / 1000)}s), ${spent.resets} resets (${Math.round(spent.reset / 1000)}s)\n`);
        const seenReloads = reloads;
        await settle();
        if (await c.eval<boolean>('!window.__impExplore?.capture').catch(() => true)) await reattach();
        const after = await capture();
        const navigated = reloads !== seenReloads;
        if (navigated) current = '';
        if (target) {
          for (const id of resolveEl(target).ids) mark(id, 'exercised');
          if (target.role === 'tab') {
            const page = /^view=([^&]+)/.exec(task.route)?.[1];
            for (const v of opts.map.views) {
              if (v.subtype === 'tab' && (!v.view || v.view === page) && (target.label === v.label || target.label.startsWith(`${v.label} `))) mark(v.id, 'exercised');
            }
          }
        }
        let changed = navigated || after.hash !== before.hash || after.effects !== before.effects;
        if (!changed && s.op === 'click') {
          // Some effects, such as a toast, only show after a slow read.
          await new Promise((r) => setTimeout(r, 1200));
          changed = (await c.eval<string>('window.__impExplore.fingerprint()').catch(() => '')) !== before.hash;
        }
        if (s.op === 'chord' || s.op === 'command') {
          if (changed) mark(s.text!, 'exercised');
        } else if (!changed && s.op === 'click' && !target?.current && s.key.split('|')[1] !== 'slider') {
          // A click on a slider already at its end rightly changes nothing.
          addFinding({
            code: coveredBy ? 'covered_control' : 'dead_control', ...where, path: path.map(stepText),
            detail: coveredBy ? `${s.label}: covered by ${coveredBy}` : s.label,
            ...(task.source ? {source: task.source} : {}),
          });
        }
        const fresh = absorb(task, path, after);
        drainApi(path);
        const opened = after.overlays > before.overlays;
        if (fresh > 2 || opened || after.leaks.length > before.leaks.length) await shoot(task, path);
        const had = new Set(before.elements.filter((e) => e.modal).map((e) => e.key));
        for (const m of after.elements) if (m.modal && !had.has(m.key)) for (const id of resolveEl(m).ids) mark(id, 'exercised');
        if (opened) {
          await pressChord(c, 'Escape');
          await settle(900);
          const left = await c.eval<number>('window.__impExplore.capture().overlays').catch(() => 0);
          if (left >= after.overlays) {
            addFinding({
              code: 'overlay_ignores_escape', ...where, path: path.map(stepText),
              detail: `${s.label}: still open after Escape`, ...(task.source ? {source: task.source} : {}),
            });
          }
        }
        const print = (): Promise<string> => c.eval<string>('window.__impExplore.fingerprint(true)').catch(() => '');
        let back = await print();
        // Undo in place when that restores the exact state: a reload is slower.
        if (back !== baseHash && !navigated && !h.dirty()) {
          if ((await c.eval<number>('history.length')) > beforeLen) await c.eval('history.back()');
          else if (await c.eval<boolean>(`location.href !== ${JSON.stringify(beforeUrl)}`)) back = '';
          else if (s.op === 'click') await perform(s, task.vp.mobile).catch(() => '');
          else await c.eval('document.activeElement?.blur?.()');
          await settle(900);
          back = await print();
        }
        if (back !== baseHash || h.dirty()) current = '';
      };

      let idle = 0;
      while (idle < 40) {
        let idx = queue.findIndex((t) => JSON.stringify([t.route, t.vp.name, t.path]) === current);
        if (idx < 0) idx = 0;
        const task = queue.splice(idx, 1)[0];
        if (!task) {
          idle += active > 0 ? 0 : 40;
          await new Promise((r) => setTimeout(r, 50));
          continue;
        }
        if (task.step && steps >= maxSteps) {
          truncated += 1;
          continue;
        }
        active += 1;
        try {
          // One retry from a fresh load separates a real failure from a slow one.
          try {
            await runTask(task);
          } catch (e: unknown) {
            // Without this a dead browser would drain the whole queue as failures.
            if (chrome?.exitCode !== null || chrome.signalCode !== null) throw new Error('Chrome exited during the run');
            process.stderr.write(`explore: retrying ${task.route} ${task.step ? stepText(task.step) : ''}: ${String(e).slice(0, 200)}\n`);
            current = '';
            await runTask(task);
          }
        } catch (e: unknown) {
          current = '';
          addFinding({
            code: task.step ? 'step_failed' : 'route_failed',
            route: task.route, viewport: task.vp.name,
            path: [...task.path, ...(task.step ? [task.step] : [])].map(stepText),
            detail: e instanceof Error ? e.message.slice(0, 300) : String(e),
          });
        } finally {
          active -= 1;
        }
      }
    } finally {
      cdp?.close();
      try {
        await craft.stopChromeAndCleanProfile(chrome, profile || null);
      } finally {
        await host?.close();
      }
    }
  };
  let active = 0;
  const began = performance.now();
  const spent = {opens: 0, resets: 0, reset: 0, load: 0};
  try {
    await Promise.all(Array.from({length: jobs}, worker));
  } finally {
    golden.dispose();
  }

  const items: ReachItem[] = [...opts.map.views, ...opts.map.modals, ...opts.map.actions].map((e) => ({
    id: e.id,
    kind: e.kind as ReachItem['kind'],
    subtype: e.subtype,
    package: e.package,
    location: `${e.file}:${e.line}`,
    label: e.label,
    status: reach.get(e.id) ?? 'unreached',
  }));
  const summary: Record<string, {total: number; exercised: number; seen: number; unreached: number}> = {};
  for (const it of items) {
    const s = (summary[`${it.kind}/${it.subtype}`] ??= {total: 0, exercised: 0, seen: 0, unreached: 0});
    s.total += 1;
    s[it.status] += 1;
  }
  const report: ExploreReport = {
    schema_version: 1,
    viewports: opts.viewports.map((v) => v.name),
    routes,
    steps,
    truncated,
    summary,
    items,
    unmapped: [...unmapped.values()].sort((a, b) => cmpStr(a.source, b.source) || cmpStr(a.tag, b.tag)),
    findings: [...findings.values()].sort(
      (a, b) => cmpStr(a.code, b.code) || cmpStr(a.route, b.route) || cmpStr(a.detail, b.detail),
    ),
    shots,
  };
  writeFileSync(join(opts.outDir, 'explore.json'), JSON.stringify(report, null, 2) + '\n');
  writeFileSync(join(opts.outDir, 'explore.md'), formatExploreMarkdown(report));
  writeFileSync(join(opts.outDir, 'explore.html'), renderExploreHtml(report));
  return report;
}

/** Committed expectations that `--check` compares a run against. */
export interface ExploreBaseline {
  readonly schema_version: 1;
  /** Fewest surfaces each viewport must operate. */
  readonly min_operated: Readonly<Record<string, number>>;
  /** Accepted findings, each with the reason it is not a defect. */
  readonly accepted: Readonly<Record<string, string>>;
}

/** Stable key of a finding: no ids, counts, line numbers, or click path. */
export function findingKey(f: ExploreFinding): string {
  const page = /^view=([^&]+)/.exec(f.route)?.[1] ?? f.route;
  const file = (f.source ?? '').replace(/:\d+$/, '');
  return `${f.code}|${page}|${file}|${f.detail.split('\n')[0]!.replace(/(returned )?\d+/g, (m, status?: string) => (status ? m : '#')).slice(0, 120)}`;
}

/** Lists every way a run falls short of the committed baseline. */
export function checkExplore(r: ExploreReport, base: ExploreBaseline): string[] {
  const out: string[] = [];
  const vp = r.viewports.join(',');
  const operated = r.items.filter((i) => i.status === 'exercised').length;
  const min = base.min_operated[vp];
  if (min === undefined) out.push(`no reach baseline for ${vp}`);
  else if (operated < min) out.push(`operated ${operated} surfaces at ${vp}, baseline is ${min}`);
  // Every page must open, including the optional ones that are off by default.
  for (const i of r.items) if (i.subtype === 'page' && i.status !== 'exercised') out.push(`page not opened: ${i.label || i.id}`);
  for (const u of r.unmapped) out.push(`rendered but missing from the static map: ${u.source} ${u.tag} "${u.label}"`);
  for (const f of r.findings) {
    // A step that could not be replayed shows up as lost reach instead.
    if (f.code === 'step_failed') continue;
    const k = findingKey(f);
    if (!(k in base.accepted)) out.push(`new finding: ${k}${f.screenshot ? ` (${f.screenshot})` : ''}`);
  }
  return [...new Set(out)];
}

const esc = (s: string): string => s.replace(/\|/g, '\\|').replace(/\s+/g, ' ').slice(0, 180);

/** Formats explore.md: reach per surface type, then findings, then gaps. */
export function formatExploreMarkdown(r: ExploreReport): string {
  const out = [
    '# Map exploration', '',
    `${r.steps} interactions across ${r.routes.length} routes at ${r.viewports.join(', ')}.` +
      (r.truncated > 0 ? ` ${r.truncated} deeper interactions were not attempted.` : ''),
    '', '| Surface | Total | Operated | Only seen | Not reached |', '| --- | ---: | ---: | ---: | ---: |',
  ];
  for (const k of Object.keys(r.summary).sort(cmpStr)) {
    const s = r.summary[k]!;
    out.push(`| ${k} | ${s.total} | ${s.exercised} | ${s.seen} | ${s.unreached} |`);
  }
  out.push('', `## Findings (${r.findings.length})`, '', '| Code | Where | Steps | Detail | Source |', '| --- | --- | --- | --- | --- |');
  for (const f of r.findings) {
    out.push(`| ${f.code} | ${esc(f.route)} @${f.viewport} | ${esc(f.path.join(' → '))} | ${esc(f.detail)} | ${f.source ?? ''} |`);
  }
  out.push('', `## Rendered controls missing from the static map (${r.unmapped.length})`, '');
  for (const u of r.unmapped) out.push(`- \`${u.source}\` ${u.tag} "${esc(u.label)}" (${u.route})`);
  const gaps = r.items.filter((i) => i.status === 'unreached');
  out.push('', `## Not reached (${gaps.length})`, '');
  for (const g of gaps) out.push(`- ${g.kind}/${g.subtype} \`${g.location}\` ${esc(g.label)}`);
  return out.join('\n') + '\n';
}

/** Renders explore.html, a filterable gallery of every distinct state. */
export function renderExploreHtml(r: ExploreReport): string {
  const cards = r.shots
    .map((s) => {
      const t = `${s.route} ${s.viewport} ${s.path.join(' → ')}`;
      return `<figure data-q="${escapeHtml(t.toLowerCase())}"><a href="${escapeHtml(s.file)}"><img loading="lazy" src="${escapeHtml(s.file)}" alt="${escapeHtml(t)}"></a><figcaption><b>${escapeHtml(s.route)}</b> ${escapeHtml(s.viewport)}<br>${escapeHtml(s.path.join(' → ') || 'as opened')}</figcaption></figure>`;
    })
    .join('\n');
  return `<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>App states</title>
<style>:root{color-scheme:light dark}body{font:14px system-ui;margin:16px}main{display:grid;gap:16px;grid-template-columns:repeat(auto-fill,minmax(320px,1fr))}figure{margin:0}img{width:100%;border:1px solid #8886}input{font:inherit;padding:8px;width:min(480px,90%);margin-bottom:16px}</style>
<h1>${r.shots.length} app states</h1><input type="search" placeholder="Filter by view or step" aria-label="Filter">
<main>${cards}</main><script>document.querySelector('input').oninput=(e)=>{for(const f of document.querySelectorAll('figure'))f.hidden=!f.dataset.q.includes(e.target.value.toLowerCase())}</script></html>\n`;
}
