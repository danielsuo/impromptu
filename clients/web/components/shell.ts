// <imp-shell> — 100dvh chromeless-first workspace root, skip link, F6 ring & safeWorkRect solver (clients/web/SPEC.md).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { type ChromeRect, type FloatAnchor, type ReservedInsets, type SafeRect, type ShellSlot, type ViewportTier, computeSafeWorkRect, ensureFocusVisible, getActiveModalRoot, isEditableElement, isElementInert, isElementVisible, resolveViewportTier } from '../core/focus';
import { type ReadonlySignal, type Signal, signal } from '../core/reactive';

export const SHELL_SLOTS: readonly ShellSlot[] = Object.freeze(['topbar', 'rail', 'main', 'drawer', 'bottombar', 'float']);
const ZERO_INSETS: ReservedInsets = Object.freeze({ top: 0, bottom: 0, start: 0, end: 0 });
const ANCHOR_RE = /^(?:top|bottom)-(?:start|center|end)$/, MAX_SCALE_RE = /(?:^|[\s,;])maximum-scale\s*=/i;
const TAB_SEL = 'a[href],button:not([disabled]),input:not([disabled]):not([type="hidden"]),select:not([disabled]),textarea:not([disabled]),summary,[contenteditable]:not([contenteditable="false"]),[tabindex]';
let shellSeq = 0;

// iOS WebKit only: cap author viewport scale to stop <16px focus auto-zoom; Safari & ignoresViewportScaleLimits keep pinch-zoom.
export function syncIosViewportFocusZoom(doc: Document, win: Window | null = doc.defaultView): boolean {
  if (!win || typeof doc.querySelector !== 'function') return false;
  try { if (win.top !== win) return false; } catch { return false; }
  const css = (win as Window & { CSS?: { supports?: (p: string, v: string) => boolean } }).CSS, meta = css?.supports?.('-webkit-touch-callout', 'none') === true ? doc.querySelector('meta[name="viewport"]') : null;
  const raw = (meta?.getAttribute('content') ?? '').trim(), base = raw.replace(/[\s,]+$/, '');
  if (!meta || MAX_SCALE_RE.test(raw)) return false;
  meta.setAttribute('content', base ? `${base}, maximum-scale=1` : 'maximum-scale=1'); return true;
}
const mkRect = (x: number, y: number, w: number, h: number): DOMRectReadOnly => {
  const cw = Math.max(0, w), ch = Math.max(0, h);
  return typeof DOMRectReadOnly === 'function' ? new DOMRectReadOnly(x, y, cw, ch) : { x, y, width: cw, height: ch, top: y, right: x + cw, bottom: y + ch, left: x, toJSON: () => ({ x, y, width: cw, height: ch }) };
};
const sameRect = (a: DOMRectReadOnly, b: DOMRectReadOnly): boolean => Math.abs(a.x - b.x) < 0.25 && Math.abs(a.y - b.y) < 0.25 && Math.abs(a.width - b.width) < 0.25 && Math.abs(a.height - b.height) < 0.25;
const sameIns = (a: ReservedInsets, b: ReservedInsets): boolean => a.top === b.top && a.bottom === b.bottom && a.start === b.start && a.end === b.end;
const px = (v: string): number => { const n = Number.parseFloat(v); return Number.isFinite(n) && n > 0 ? n : 0; };

export class ImpShell extends HTMLElement {
  static readonly observedAttributes = ['skip-label', 'kb-threshold'];
  private readonly _uid = `imp-shell-${++shellSeq}`;
  private readonly _safeRect: Signal<DOMRectReadOnly> = signal(mkRect(0, 0, 0, 0), { equals: sameRect });
  private readonly _insets: Signal<ReservedInsets> = signal(ZERO_INSETS, { equals: sameIns });
  private readonly _tier: Signal<ViewportTier> = signal<ViewportTier>('wide'); private readonly _kbOpen: Signal<boolean> = signal(false);
  private _skip: HTMLAnchorElement | null = null; private _probe: HTMLDivElement | null = null;
  private _ac: AbortController | null = null; private _vvAc: AbortController | null = null; private _vvRef: VisualViewport | null = null;
  private _ro: ResizeObserver | null = null; private _mo: MutationObserver | null = null;
  private _raf: number | null = null; private _drivable: DrivableHandle | null = null; private _baseW = 0; private _baseH = 0; private _layKb = false; private _vvOn = false;

  get skipLabel(): string { return this.getAttribute('skip-label') || 'Skip to main content'; }
  set skipLabel(v: string) { if (v) this.setAttribute('skip-label', v); else this.removeAttribute('skip-label'); }
  get kbThreshold(): number { const n = Number(this.getAttribute('kb-threshold')); return Number.isFinite(n) && n > 0 ? n : 80; }
  set kbThreshold(v: number) { if (Number.isFinite(v) && v > 0) this.setAttribute('kb-threshold', String(v)); else this.removeAttribute('kb-threshold'); }
  get safeWorkRect(): ReadonlySignal<DOMRectReadOnly> { return this._safeRect; }
  get reservedInsets(): ReadonlySignal<ReservedInsets> { return this._insets; }
  get tier(): ReadonlySignal<ViewportTier> { return this._tier; }
  get keyboardOpen(): ReadonlySignal<boolean> { return this._kbOpen; }

  focusMain(): boolean { const m = this._mainEl(); return m ? this._focusInto(m) : false; }

  cycleRegion(dir: 1 | -1 = 1): HTMLElement | null {
    const doc = this.ownerDocument, modal = getActiveModalRoot(doc);
    const regions = this._regions().filter((el) => isElementVisible(el) && !isElementInert(el) && (!modal || modal.contains(el)));
    if (!regions.length) return null;
    const ae = doc.activeElement; let cur = -1;
    for (let i = regions.length - 1; i >= 0; i--) if (ae && (regions[i] === ae || regions[i]!.contains(ae))) { cur = i; break; }
    for (let step = 1; step <= regions.length; step++) {
      const t = regions[cur < 0 ? (dir > 0 ? step - 1 : regions.length - step) : (cur + dir * step + regions.length * 2) % regions.length]!;
      if (this._focusInto(t)) return t;
    }
    return null;
  }

  scheduleMeasure(): void {
    if (this._raf === null) { if (typeof requestAnimationFrame === 'function') this._raf = requestAnimationFrame(() => { this._raf = null; this.measure(); }); else this.measure(); }
  }
  measure(): DOMRectReadOnly {
    if (this._raf !== null && typeof cancelAnimationFrame === 'function') { cancelAnimationFrame(this._raf); this._raf = null; }
    const doc = this.ownerDocument, win = this.isConnected ? doc.defaultView : null;
    if (!win) return this._safeRect.peek();
    this._bindVv(win); this._syncRails();
    const sr = this.getBoundingClientRect(), rtl = win.getComputedStyle(this).direction === 'rtl';
    const pcs = this._probe ? win.getComputedStyle(this._probe) : null;
    const [saT, saB, saL, saR] = pcs ? [px(pcs.paddingBlockStart), px(pcs.paddingBlockEnd), px(pcs.paddingInlineStart), px(pcs.paddingInlineEnd)] : [0, 0, 0, 0];
    const extKb = px(win.getComputedStyle(doc.documentElement).getPropertyValue('--imp-inset-kb')), thr = this.kbThreshold;
    const [vw, vh, ae] = [win.innerWidth, win.innerHeight, doc.activeElement], ed = isEditableElement(ae) || ae?.tagName === 'IFRAME';
    const mob = (vw > 0 && vw <= 768) || Boolean(win.matchMedia?.('(pointer: coarse), (hover: none) and (any-pointer: coarse)').matches);
    const atBot = sr.height > 0 && Math.abs(sr.bottom - vh) <= 2, vv = win.visualViewport, vvOk = Boolean(vv && atBot && Math.abs((vv.scale || 1) - 1) < 0.05);
    const rawT = vvOk && Math.abs(sr.top) <= 2 ? Math.max(0, Math.min(vh, Math.round(vv!.offsetTop))) : 0;
    const rawB = vvOk ? Math.max(0, Math.round(sr.bottom - (vv!.offsetTop + vv!.height))) : 0, vvUse = rawT + rawB > 0 && (rawT + rawB >= thr || extKb > 0 || this._vvOn || (mob && ed));
    const [vvTop, vvKb] = vvUse ? [rawT, rawB] : [0, 0]; this._vvOn = vvTop + vvKb > 0;
    if (Math.abs(vw - this._baseW) > 2 || vh > this._baseH || (!ed && !this._layKb)) { this._baseW = vw; this._baseH = vh; this._layKb = false; }
    this._layKb = Boolean(atBot && mob && this._baseH - vh >= 120 && (ed || this._layKb));
    const st = this.style, setV = (k: string, v: string): void => { if (st.getPropertyValue(k) !== v) st.setProperty(k, v); };
    const rawKb = Math.max(0, extKb - vvTop, vvKb); const keyboardPx = sr.height > 0 ? Math.min(Math.max(0, Math.round(sr.height) - vvTop), rawKb) : rawKb; const kbOn = keyboardPx + vvTop >= thr || this._layKb;
    const safeArea: ReservedInsets = { top: saT + vvTop, bottom: kbOn ? 0 : Math.max(0, saB - keyboardPx), start: rtl ? saR : saL, end: rtl ? saL : saR };
    const writeKb = (): void => { setV('--_shell-vv-top', `${vvTop}px`); setV('--imp-inset-kb', `${keyboardPx}px`); this.toggleAttribute('data-kb-open', kbOn); };
    const kbDirty = vvTop !== px(st.getPropertyValue('--_shell-vv-top')) || keyboardPx !== px(st.getPropertyValue('--imp-inset-kb')) || kbOn !== this.hasAttribute('data-kb-open');
    if (kbDirty) writeKb(); // Flush keyboard padding before chrome reads only when effective values change.
    let [bT, bB, bS, bE] = [safeArea.top, safeArea.bottom + keyboardPx, safeArea.start, safeArea.end];
    const chrome: ChromeRect[] = [], floats: { el: HTMLElement; anchor: FloatAnchor }[] = [];
    const toLocal = (r: DOMRect): SafeRect => { const left = r.left - sr.left, top = r.top - sr.top; return { x: left, y: top, left, top, width: r.width, height: r.height, right: left + r.width, bottom: top + r.height }; };
    for (const ch of Array.from(this.children)) {
      if (!(ch instanceof HTMLElement) || ch.dataset['part'] || ch.hidden || isElementInert(ch, true)) continue; // Ignore modal-trap inert so drawers keep insets.
      if (!ch.dataset['slot']) { const s = ch.getAttribute('slot'); if (s && (SHELL_SLOTS as readonly string[]).includes(s)) ch.dataset['slot'] = s; }
      const slot = ch.dataset['slot'];
      if (slot === 'float') {
        const a = (ch.getAttribute('anchor') ?? ch.dataset['anchor'] ?? '').trim(), p = ch.getAttribute('pin');
        if (ANCHOR_RE.test(a) && p !== 'none' && p !== 'docked') floats.push({ el: ch, anchor: a as FloatAnchor });
      } else if ((slot === 'topbar' || slot === 'rail' || slot === 'bottombar') && isElementVisible(ch)) {
        const cr = ch.getBoundingClientRect(); if (cr.width <= 0 || cr.height <= 0) continue;
        const loc = toLocal(cr); chrome.push({ slot, rect: loc });
        if (slot === 'topbar') bT = Math.max(bT, Math.ceil(loc.bottom));
        else if (slot === 'bottombar') bB = Math.max(bB, Math.ceil(sr.height - loc.top));
        else if (rtl ? loc.left + loc.width >= sr.width / 2 : loc.left <= sr.width / 2) bS = Math.max(bS, Math.ceil(rtl ? sr.width - loc.left : loc.right));
        else bE = Math.max(bE, Math.ceil(rtl ? loc.right : sr.width - loc.left));
      }
    }
    const hasBot = chrome.some((c) => c.slot === 'bottombar'), me = hasBot ? this._mainEl() : null, mainOver = Boolean(hasBot && me && isElementVisible(me) && me.getBoundingClientRect().bottom > sr.bottom - bB + 1);
    const writeBounds = (): void => { setV('--_shell-top', `${bT}px`); setV('--_shell-bottom', `${bB}px`); setV('--_shell-start', `${bS}px`); setV('--_shell-end', `${bE}px`); };
    if (floats.length) {
      if (px(st.getPropertyValue('--_shell-top')) !== bT || px(st.getPropertyValue('--_shell-bottom')) !== bB || px(st.getPropertyValue('--_shell-start')) !== bS || px(st.getPropertyValue('--_shell-end')) !== bE) writeBounds();
      for (const { el, anchor } of floats) { if (!isElementVisible(el)) continue; const cr = el.getBoundingClientRect(); if (cr.width > 0 && cr.height > 0) chrome.push({ slot: 'float', anchor, rect: toLocal(cr) }); }
    }
    const { insets: raw } = computeSafeWorkRect({ width: sr.width, height: sr.height }, { chrome, safeArea, keyboardPx, rtl });
    const insets: ReservedInsets = { top: Math.ceil(raw.top), bottom: Math.ceil(raw.bottom), start: Math.ceil(raw.start), end: Math.ceil(raw.end) };
    const next = mkRect(sr.left + (rtl ? insets.end : insets.start), sr.top + insets.top, sr.width - insets.start - insets.end, sr.height - insets.top - insets.bottom);
    const drwB = Math.max(0, insets.bottom - (hasBot ? bB : keyboardPx)), mainB = `${mainOver ? Math.max(0, insets.bottom - keyboardPx) : drwB}px`, prevMainB = st.getPropertyValue('--_shell-main-reserve-bottom');
    if (!kbDirty) writeKb(); writeBounds(); for (const k of ['top', 'bottom', 'start', 'end'] as const) setV(`--imp-reserve-${k}`, `${insets[k]}px`);
    setV('--_shell-drawer-reserve-bottom', `${drwB}px`); setV('--_shell-main-reserve-bottom', mainB); setV('--_shell-main-reserve-top', `${Math.max(0, insets.top - vvTop)}px`); if (!this.hasAttribute('data-safe-work-rect')) this.setAttribute('data-safe-work-rect', '');
    const tier = resolveViewportTier(sr.width || win.innerWidth); if (this.dataset['tier'] !== tier) this.dataset['tier'] = tier; this._kbOpen.value = kbOn; this._tier.value = tier;
    const prev = this._safeRect.peek(); this._insets.value = insets; this._safeRect.value = next;
    if (!sameRect(prev, next) || (prevMainB !== '' && mainB !== prevMainB)) { this._drivable?.bumpEpoch(); this.dispatchEvent(new CustomEvent('imp-safe-rect-change', { bubbles: true, composed: true, detail: { rect: next, insets, keyboardOpen: kbOn } })); }
    return next;
  }

  connectedCallback(): void {
    for (const k of ['skipLabel', 'kbThreshold'] as const) if (Object.prototype.hasOwnProperty.call(this, k)) { const s = this as unknown as Record<string, unknown>, v = s[k]; delete s[k]; s[k] = v; }
    if (!this._skip) {
      const skip = document.createElement('a'), probe = document.createElement('div');
      skip.dataset['part'] = 'skip-link'; skip.href = `#${this._uid}-main`;
      probe.dataset['part'] = 'inset-probe'; probe.setAttribute('aria-hidden', 'true');
      this.prepend(skip); this.appendChild(probe); this._skip = skip; this._probe = probe;
    }
    this._syncSkip(); this._ac?.abort();
    const ac = (this._ac = new AbortController()), doc = this.ownerDocument, win = doc.defaultView; syncIosViewportFocusZoom(doc, win);
    this._skip.addEventListener('click', (ev: MouseEvent) => { ev.preventDefault(); this.focusMain(); }, { signal: ac.signal });
    doc.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (ev.defaultPrevented || ev.key !== 'F6' || ev.ctrlKey || ev.metaKey || ev.altKey || ev.isComposing || ev.keyCode === 229 || this.inert) return;
      const ae = doc.activeElement;
      if (ae?.closest?.('[aria-modal="true"], dialog:modal') || (ae?.closest?.('imp-shell') && ae.closest('imp-shell') !== this)) return;
      if (this.cycleRegion(ev.shiftKey ? -1 : 1)) ev.preventDefault();
    }, { signal: ac.signal });
    const sched = (): void => { if (typeof requestAnimationFrame === 'function') this.scheduleMeasure(); };
    win?.addEventListener('resize', () => this.measure(), { passive: true, signal: ac.signal });
    win?.addEventListener('orientationchange', () => this.measure(), { passive: true, signal: ac.signal });
    win?.addEventListener('scroll', sched, { passive: true, signal: ac.signal });
    if (win) this._bindVv(win);
    if (typeof ResizeObserver === 'function') { this._ro = new ResizeObserver(sched); this._syncRo(); }
    if (typeof MutationObserver === 'function') {
      this._mo = new MutationObserver((rs) => { if (rs.some((r) => r.type === 'childList')) this._syncMo(doc); this._syncRails(); this._syncSkip(); this._syncRo(); sched(); });
      this._syncMo(doc);
    }
    this._drivable = attachDrivable(this, {
      kind: 'shell', label: () => this.getAttribute('aria-label') ?? 'Workspace shell',
      state: () => {
        const r = this._safeRect.peek(), i = this._insets.peek();
        return { tier: this._tier.peek(), keyboardOpen: this._kbOpen.peek(), safeWorkRect: { x: r.x, y: r.y, width: r.width, height: r.height }, insets: { ...i } };
      },
      commands: [
        { id: 'shell.focus_main', title: 'Focus main', description: 'Move focus to the main workspace region.', door: 'read', capabilities: ['ui.navigate'], run: () => this.focusMain() },
        { id: 'shell.cycle_region', title: 'Cycle region', description: 'Cycle focus across panes and landmarks (F6).', door: 'read', capabilities: ['ui.navigate'],
          argsSchema: { type: 'object', properties: { reverse: { type: 'boolean' } }, additionalProperties: false },
          run: (a) => Boolean(this.cycleRegion(a['reverse'] ? -1 : 1)) },
      ],
    }, { signal: ac.signal });
    this._syncRails(); if (win && win.innerWidth > 0) { const t = resolveViewportTier(win.innerWidth); if (this.dataset['tier'] !== t) this.dataset['tier'] = t; this._tier.value = t; } this.scheduleMeasure();
  }

  disconnectedCallback(): void {
    if (this._raf !== null && typeof cancelAnimationFrame === 'function') cancelAnimationFrame(this._raf);
    this._raf = null; this._ro?.disconnect(); this._ro = null; this._mo?.disconnect(); this._mo = null;
    this._vvAc?.abort(); this._vvAc = null; this._vvRef = null; this._ac?.abort(); this._ac = null; this._drivable = null;
  }

  attributeChangedCallback(name: string, prev: string | null, next: string | null): void {
    if (prev !== next && this.isConnected) { if (name === 'skip-label') this._syncSkip(); else this.measure(); }
  }

  private _bindVv(win: Window): void {
    const vv = win.visualViewport ?? null;
    if (vv === this._vvRef) return;
    this._vvAc?.abort(); this._vvAc = null; this._vvRef = vv;
    if (!vv || !this._ac || this._ac.signal.aborted) return;
    const vac = (this._vvAc = new AbortController()), fn = (): void => { this.measure(); };
    vv.addEventListener('resize', fn, { passive: true, signal: vac.signal });
    vv.addEventListener('scroll', fn, { passive: true, signal: vac.signal });
  }
  private _syncMo(doc: Document): void {
    if (!this._mo) return; this._mo.disconnect();
    this._mo.observe(this, { childList: true, attributes: true, attributeFilter: ['dir'] });
    this._mo.observe(doc.documentElement, { attributes: true, attributeFilter: ['style', 'dir', 'data-text-scale', 'data-density'] });
    for (const c of Array.from(this.children)) if (c instanceof HTMLElement && !c.dataset['part']) this._mo.observe(c, { attributes: true, attributeFilter: ['hidden', 'data-slot', 'data-side', 'slot'] });
  }
  private _syncRails(): void {
    let s = false, e = false;
    for (const c of Array.from(this.children)) if (c instanceof HTMLElement && !c.dataset['part']) {
      if (!c.dataset['slot']) { const sl = c.getAttribute('slot'); if (sl && (SHELL_SLOTS as readonly string[]).includes(sl)) c.dataset['slot'] = sl; }
      if (!c.hidden && c.dataset['slot'] === 'rail') { if (c.dataset['side'] === 'end') e = true; else s = true; }
    }
    this.toggleAttribute('data-has-rail-start', s); this.toggleAttribute('data-has-rail-end', e);
  }
  private _syncRo(): void {
    if (!this._ro) return; this._ro.disconnect(); this._ro.observe(this);
    for (const c of Array.from(this.children)) if (c instanceof HTMLElement && !c.dataset['part'] && c.dataset['slot'] && c.dataset['slot'] !== 'main') this._ro.observe(c, { box: 'border-box' });
  }
  private _mainEl(): HTMLElement | null {
    return (Array.from(this.children).find((c) => c instanceof HTMLElement && !c.dataset['part'] && (!c.dataset['slot'] || c.dataset['slot'] === 'main')) as HTMLElement | undefined) ?? null;
  }
  private _syncSkip(): void {
    if (!this._skip) return; this._skip.textContent = this.skipLabel;
    const m = this._mainEl(); if (m) { if (!m.id) m.id = `${this._uid}-main`; this._skip.href = `#${m.id}`; }
  }
  private _regions(): HTMLElement[] {
    const out: HTMLElement[] = [];
    for (const c of Array.from(this.children)) {
      if (!(c instanceof HTMLElement) || c.dataset['part']) continue;
      if ((c.dataset['slot'] ?? 'main') === 'main') {
        const ps = Array.from(c.querySelectorAll<HTMLElement>('imp-pane')).filter((p) => !p.closest('imp-pane imp-pane'));
        if (ps.length) out.push(...ps); else out.push(c);
      } else out.push(c);
    }
    return out;
  }
  private _focusInto(region: HTMLElement): boolean {
    const first = Array.from(region.querySelectorAll<HTMLElement>(TAB_SEL)).find((e) => e.tabIndex >= 0 && isElementVisible(e) && !isElementInert(e));
    const t = first ?? region;
    if (t === region && !region.hasAttribute('tabindex') && region.tabIndex < 0) region.setAttribute('tabindex', '-1');
    t.focus({ preventScroll: true }); ensureFocusVisible(t);
    return this.ownerDocument.activeElement === t;
  }
}

export function defineShell(): void { if (typeof customElements !== 'undefined' && !customElements.get('imp-shell')) customElements.define('imp-shell', ImpShell); }
defineShell();
