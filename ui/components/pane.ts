// <imp-pane> — split/float workspace pane with 3-level pin, quiet grab pill & >=8px safeWorkRect clamp (ui/SPEC.md §§6.2–6.4, 7.3 #73).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { resolveSafeWorkRect } from '../core/floating';
import { registerFocusRegion } from '../core/focus';
import { attachDrag } from '../core/gesture';
import { type FloatAnchor, type FloatGeometry, type PanePin, type SafeRect, clampFloatGeometry } from '../core/layout';
import { attachPress } from '../core/press';
import { type ReadonlySignal, effect } from '../core/reactive';
import { type PaneSlideOptions, type PaneSlideSide, type VisibleResizeObserver, cancelPaneSlide, createVisibleResizeObserver, isInInactivePane, isRtl, runPaneSlide, syncPaneContainment, upgradeProps } from './scroll_helpers';
export type { PaneSlideOptions, PaneSlideSide };
export type PanePinMode = 'docked' | 'auto' | 'float' | PanePin;
export type PaneChrome = 'quiet' | 'none';
export const SAFE_FLOAT_MARGIN_PX = 8;
const fmtSlide = (x: number, y: number): string => `translate3d(${x}%, ${y}%, 0)`;
export const slidePane = (el: HTMLElement, open: boolean, opts?: PaneSlideOptions): boolean => runPaneSlide(el, open, fmtSlide, opts);

const PINS = new Set<string>(['docked', 'auto', 'float', 'none', 'viewport', 'global']);
const ANCHORS = new Set<string>(['top-start', 'top-center', 'top-end', 'bottom-start', 'bottom-center', 'bottom-end', 'free']);
const SAFE_SIZE_RE = /^(?:\d+(?:\.\d+)?(?:px|%|rem|em|dvh|dvw)|auto|fit-content|(?:min|max|clamp|calc)\([0-9a-zA-Z\s.+\-*/%,]+\))$/;
interface ShellLike extends HTMLElement { readonly safeWorkRect?: ReadonlySignal<DOMRectReadOnly>; measure?(): DOMRectReadOnly; }
let paneSeq = 0, mruSeq = 0;

const parseOffset = (raw: string | null, fb: readonly [number, number]): readonly [number, number] => {
  const p = raw ? raw.split(/[\s,]+/).filter(Boolean).map(Number) : [];
  return p.length >= 2 && Number.isFinite(p[0]) && Number.isFinite(p[1]) ? [p[0]!, p[1]!] : fb;
};

export class ImpPane extends HTMLElement {
  static readonly observedAttributes = ['widget', 'label', 'pin', 'anchor', 'offset', 'width', 'height', 'minimized', 'chrome', 'hidden', 'data-pane-inactive', 'data-detail-hidden'];
  private readonly _uid = `imp-pane-${++paneSeq}`;
  private _offset: readonly [number, number] | null = null; private _appliedOffset: readonly [number, number] = [16, 16];
  private _bar: HTMLDivElement | null = null; private _grab: HTMLButtonElement | null = null; private _dockBtn: HTMLButtonElement | null = null;
  private _ac: AbortController | null = null; private _ro: VisibleResizeObserver | null = null; private _drivable: DrivableHandle | null = null;

  get widget(): string { return this.getAttribute('widget') ?? ''; }
  set widget(v: string) { if (v) this.setAttribute('widget', v); else this.removeAttribute('widget'); }
  get label(): string { return this.getAttribute('label') ?? ''; }
  set label(v: string) { if (v) this.setAttribute('label', v); else this.removeAttribute('label'); }
  get pin(): PanePinMode { const v = this.getAttribute('pin'); return v && PINS.has(v) ? (v as PanePinMode) : 'docked'; }
  set pin(v: PanePinMode) { this.setAttribute('pin', PINS.has(v) ? v : 'docked'); }
  get anchor(): FloatAnchor | undefined { const v = this.getAttribute('anchor'); return v && ANCHORS.has(v) ? (v as FloatAnchor) : undefined; }
  set anchor(v: FloatAnchor | undefined) { if (v && ANCHORS.has(v)) this.setAttribute('anchor', v); else this.removeAttribute('anchor'); }
  get offset(): readonly [number, number] { return this._offset ?? parseOffset(this.getAttribute('offset'), this.isFreeFloat ? [16, 16] : [0, 0]); }
  set offset(v: readonly [number, number]) {
    if (Array.isArray(v) && v.length >= 2 && Number.isFinite(v[0]) && Number.isFinite(v[1])) { this._offset = [v[0], v[1]]; this.setAttribute('offset', `${v[0]},${v[1]}`); }
  }
  get width(): number | string | undefined { const r = this.getAttribute('width')?.trim(); if (!r) return undefined; const n = Number(r); return Number.isFinite(n) && n > 0 ? n : r; }
  set width(v: number | string | undefined) { if (v === undefined || v === '') this.removeAttribute('width'); else this.setAttribute('width', typeof v === 'number' ? String(Math.max(1, v)) : v.trim()); }
  get height(): number | 'auto' | undefined { const r = this.getAttribute('height')?.trim(); if (!r) return undefined; if (r === 'auto') return 'auto'; const n = Number(r); return Number.isFinite(n) && n > 0 ? n : undefined; }
  set height(v: number | 'auto' | undefined) { if (v === undefined) this.removeAttribute('height'); else this.setAttribute('height', v === 'auto' ? 'auto' : String(Math.max(1, v))); }
  get minimized(): boolean { return this.hasAttribute('minimized'); }
  set minimized(v: boolean) { this.toggleAttribute('minimized', v); }
  get chrome(): PaneChrome { return this.getAttribute('chrome') === 'none' ? 'none' : 'quiet'; }
  set chrome(v: PaneChrome) { this.setAttribute('chrome', v === 'none' ? 'none' : 'quiet'); }
  get isFreeFloat(): boolean { const a = this.anchor; return (!a || a === 'free') && (this.pin === 'float' || (this.dataset['slot'] === 'float' && !this.hasAttribute('pin'))); }
  get isAnchoredFloat(): boolean { const a = this.anchor, rp = this.getAttribute('pin'); return Boolean(a && a !== 'free') && (this.pin === 'float' || this.pin === 'global' || (this.dataset['slot'] === 'float' && (!rp || (rp !== 'docked' && rp !== 'none')))); }
  get appliedOffset(): readonly [number, number] { return this._appliedOffset; }

  moveBy(inlineDx: number, dy: number): void { if (this.isFreeFloat) { this.offset = [this._appliedOffset[0] + inlineDx, this._appliedOffset[1] + dy]; this._sync(); } }
  slide(open: boolean, opts?: PaneSlideOptions): boolean { return slidePane(this, open, opts); }
  connectedCallback(): void {
    upgradeProps(this, ['widget', 'label', 'pin', 'anchor', 'offset', 'width', 'height', 'minimized', 'chrome']);
    if (!this.dataset['paneId']) this.dataset['paneId'] = this.id || this._uid;
    if (!this._bar) {
      const bar = document.createElement('div'), grab = document.createElement('button');
      const pill = document.createElement('span'), title = document.createElement('span'), dock = document.createElement('button');
      bar.dataset['part'] = 'grab-bar'; grab.type = 'button'; grab.dataset['part'] = 'grab';
      pill.dataset['part'] = 'pill'; pill.setAttribute('aria-hidden', 'true'); title.dataset['part'] = 'title';
      dock.type = 'button'; dock.dataset['part'] = 'dock'; dock.textContent = 'Dock';
      grab.append(pill, title); bar.append(grab, dock); this.prepend(bar);
      this._bar = bar; this._grab = grab; this._dockBtn = dock;
    }
    this._ac?.abort();
    const ac = (this._ac = new AbortController());
    registerFocusRegion(this, ac.signal);
    this.addEventListener('pointerdown', () => { if (this.isFreeFloat) this.dataset['mru'] = String(++mruSeq); }, { passive: true, signal: ac.signal });
    let sx = 0, sy = 0, moved = false;
    attachDrag(this._grab!, {
      signal: ac.signal, role: 'splitter', axis: 'both', canStart: () => this.isFreeFloat,
      onFrame: (f) => {
        if (f.phase === 'start') { [sx, sy] = this._appliedOffset; moved = false; this.toggleAttribute('data-dragging', true); }
        else if (f.phase === 'move') { moved = true; this._offset = [sx + f.inlineDx, sy + f.dy]; this._sync(); }
        else if (f.phase === 'cancel') { this.toggleAttribute('data-dragging', false); this._offset = [sx, sy]; this._sync(); }
        else {
          this.toggleAttribute('data-dragging', false);
          if (moved) {
            this.setAttribute('offset', `${this._appliedOffset[0]},${this._appliedOffset[1]}`);
            this.dispatchEvent(new CustomEvent('imp-change', { bubbles: true, composed: true, detail: { offset: this._appliedOffset, pin: this.pin } }));
          }
        }
      },
    });
    attachPress(this._grab!, { signal: ac.signal, onPress: () => { if (!this.isFreeFloat && !this.isAnchoredFloat && !moved) this._emitPin('float'); moved = false; } });
    this._grab!.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (!this.isFreeFloat || ev.ctrlKey || ev.metaKey || ev.altKey) return;
      const step = ev.shiftKey ? 64 : 16, sgn = isRtl(this) ? -1 : 1;
      if (ev.key === 'ArrowRight' || ev.key === 'ArrowLeft') { ev.preventDefault(); this.moveBy((ev.key === 'ArrowRight' ? step : -step) * sgn, 0); }
      else if (ev.key === 'ArrowDown' || ev.key === 'ArrowUp') { ev.preventDefault(); this.moveBy(0, ev.key === 'ArrowDown' ? step : -step); }
    }, { signal: ac.signal });
    attachPress(this._dockBtn!, { signal: ac.signal, onPress: () => this._emitPin('docked') });

    const shell = this.closest('imp-shell') as ShellLike | null;
    if (shell?.safeWorkRect) effect(() => { const r = shell.safeWorkRect!.value; if (!isInInactivePane(this) || !this._ro) this._sync(r); }, { signal: ac.signal });
    else { shell?.addEventListener('imp-safe-rect-change', (e: Event) => { if (!isInInactivePane(this)) this._sync((e as CustomEvent<{ rect?: DOMRectReadOnly }>).detail?.rect); }, { signal: ac.signal }); this.ownerDocument.defaultView?.addEventListener('resize', () => { if (!isInInactivePane(this)) this._sync(); }, { passive: true, signal: ac.signal }); this._sync(); }
    if (this._bar) { this._ro = createVisibleResizeObserver(this, () => { if (this.isFreeFloat) this._sync(); }, { probe: this._bar, onResume: () => this._sync(), signal: ac.signal }); if (this.isFreeFloat) this._ro.observe(this._bar); } syncPaneContainment(this);
    this._drivable = attachDrivable(this, {
      kind: 'pane', label: () => this.label || this.widget || this.id || 'Pane',
      state: () => ({ widget: this.widget, pin: this.pin, anchor: this.anchor ?? null, floating: this.isFreeFloat || this.isAnchoredFloat, minimized: this.minimized, offset: [...this._appliedOffset] }),
      commands: [
        { id: 'pane.set_pin', title: 'Set pane pin', description: 'Set pane pin mode.', door: 'two-way', capabilities: ['ui.layout'],
          argsSchema: { type: 'object', required: ['pin'], additionalProperties: false, properties: { pin: { type: 'string', enum: ['docked', 'auto', 'float', 'viewport', 'global'] } } },
          run: (a) => { const p = a['pin'], next: PanePinMode = typeof p === 'string' && PINS.has(p) ? (p as PanePinMode) : 'docked', prev = this.pin; this.pin = next; return { value: this.pin, undo: () => { this.pin = prev; }, redo: () => { this.pin = next; } }; } },
        { id: 'pane.move', title: 'Move floating pane', description: 'Move free-floating pane within safeWorkRect.', door: 'two-way', capabilities: ['ui.layout'],
          argsSchema: { type: 'object', required: ['x', 'y'], additionalProperties: false, properties: { x: { type: 'number' }, y: { type: 'number' } } },
          run: (a) => { const [x, y] = [Number(a['x'] ?? 0), Number(a['y'] ?? 0)], prev = this.offset; if (Number.isFinite(x) && Number.isFinite(y)) this.offset = [x, y]; return { value: [...this._appliedOffset], undo: () => { this.offset = prev; }, redo: () => { this.offset = [x, y]; } }; } },
        { id: 'pane.toggle_minimize', title: 'Minimize pane', description: 'Toggle minimized state on a floating pane.', door: 'two-way', capabilities: ['ui.layout'],
          run: () => { const p = this.minimized; this.minimized = !p; return { value: this.minimized, undo: () => { this.minimized = p; }, redo: () => { this.minimized = !p; } }; } },
      ],
    }, { signal: ac.signal });
  }

  disconnectedCallback(): void { cancelPaneSlide(this); this._ro?.disconnect(); this._ro = null; this._ac?.abort(); this._ac = null; this._drivable = null; }

  attributeChangedCallback(name: string, prev: string | null, next: string | null): void {
    if (prev === next) return;
    if (name === 'offset') this._offset = next ? parseOffset(next, [0, 0]) : null;
    if (this.isConnected) {
      if (name === 'hidden' || name === 'data-pane-inactive' || name === 'data-detail-hidden') { syncPaneContainment(this); return; } this._sync();
      if (name === 'anchor' || name === 'pin' || name === 'offset' || name === 'width' || name === 'height') (this.closest('imp-shell') as ShellLike | null)?.measure?.();
    }
  }

  private _emitPin(next: 'docked' | 'float'): void {
    this.pin = next;
    this.dispatchEvent(new CustomEvent('imp-action', { bubbles: true, composed: true, detail: { id: next === 'float' ? 'float' : 'dock' } }));
    this.dispatchEvent(new CustomEvent('imp-change', { bubbles: true, composed: true, detail: { pin: this.pin, offset: this._appliedOffset } }));
  }

  private _sync(explicitSafe?: DOMRectReadOnly): void {
    const lbl = this.label, w = this.widget, free = this.isFreeFloat, anch = this.isAnchoredFloat;
    if (w) this.dataset['widget'] = w; else delete this.dataset['widget'];
    if (lbl) { this.setAttribute('aria-label', lbl); if (!this.hasAttribute('role') && this.chrome !== 'none') this.setAttribute('role', 'region'); }
    this.toggleAttribute('data-free-float', free); this.toggleAttribute('data-anchored-float', anch);
    if (this._bar && this._grab && this._dockBtn) {
      this._bar.hidden = this.chrome === 'none' || anch; this._dockBtn.hidden = !free; if (free) this._ro?.observe(this._bar); else this._ro?.unobserve(this._bar);
      const nm = lbl || w || 'pane';
      this._grab.setAttribute('aria-label', free ? `Move ${nm}` : `Float ${nm}`);
      this._dockBtn.setAttribute('aria-label', `Dock ${nm}`);
      const ttl = this._grab.querySelector<HTMLElement>('[data-part="title"]');
      if (ttl) ttl.textContent = free ? (lbl || w || 'Pane') : '';
    }
    const clear = (): void => {
      for (const p of ['inset-inline-start', 'inset-block-start', 'inline-size', 'block-size', 'max-block-size', '--_off-x', '--_off-y', '--_float-w']) this.style.removeProperty(p);
      this.removeAttribute('data-compact-float');
    };
    if (anch) {
      clear(); this.style.setProperty('--_off-x', `${this.offset[0]}px`); this.style.setProperty('--_off-y', `${this.offset[1]}px`);
      const wd = this.width, h = this.height;
      if (typeof wd === 'number') this.style.setProperty('--_float-w', `${wd}px`);
      else if (typeof wd === 'string' && SAFE_SIZE_RE.test(wd)) this.style.setProperty('--_float-w', wd);
      if (typeof h === 'number') this.style.setProperty('block-size', `${h}px`);
      this._drivable?.bumpEpoch(); return;
    }
    if (!free || isInInactivePane(this)) { if (!free) clear(); this._drivable?.bumpEpoch(); return; }

    const shell = this.closest('imp-shell') as ShellLike | null;
    const safe = explicitSafe ?? shell?.safeWorkRect?.value ?? resolveSafeWorkRect(this);
    const box: SafeRect = { x: safe.x, y: safe.y, left: safe.left, top: safe.top, width: safe.width, height: safe.height, right: safe.right, bottom: safe.bottom };
    const m = SAFE_FLOAT_MARGIN_PX, hdr = Math.max(32, Math.ceil(this._bar?.getBoundingClientRect().height || 32));
    const host = (this.offsetParent instanceof HTMLElement ? this.offsetParent : shell) ?? null;
    const hr = host ? host.getBoundingClientRect() : { left: 0, top: 0, right: safe.right, bottom: safe.bottom };
    const rtl = isRtl(host ?? this);
    const rawIn = rtl ? hr.right - safe.right : safe.left - hr.left, rawBl = safe.top - hr.top;
    const baseIn = Math.ceil(rawIn), baseBl = Math.ceil(rawBl);
    const effW = Math.max(0, Math.floor(safe.width - (baseIn - rawIn))), effH = Math.max(0, Math.floor(safe.height - (baseBl - rawBl)));

    const geom: FloatGeometry = {
      anchor: 'free', offset: this.offset, width: this.width ?? 320,
      ...(this.height !== undefined ? { height: this.height } : {}), ...(this.minimized ? { minimized: true } : {}),
    };
    const cl = clampFloatGeometry(geom, box, hdr);
    const cw = Math.min(typeof cl.width === 'number' ? cl.width : 320, Math.max(0, effW - m * 2));
    const maxX = Math.max(m, effW - cw - m), maxY = Math.max(m, effH - hdr - m - 2);
    const cx = effW >= m * 2 ? Math.min(maxX, Math.max(m, Math.round(cl.offset[0]))) : 0;
    const cy = effH >= m * 2 ? Math.min(maxY, Math.max(m, Math.round(cl.offset[1]))) : 0;
    const maxH = Math.max(hdr, effH - cy - m);
    const ch = this.minimized ? Math.min(hdr + 2, maxH) : typeof cl.height === 'number' ? Math.min(cl.height, maxH) : undefined;
    this._appliedOffset = [cx, cy];
    this.style.setProperty('inset-inline-start', `${baseIn + cx}px`);
    this.style.setProperty('inset-block-start', `${baseBl + cy}px`);
    this.style.setProperty('inline-size', `${cw}px`);
    if (ch !== undefined) this.style.setProperty('block-size', `${ch}px`); else this.style.removeProperty('block-size');
    this.style.setProperty('max-block-size', `${maxH}px`);
    this.toggleAttribute('data-compact-float', safe.width < 640 || safe.height < 420);
    this._drivable?.bumpEpoch();
  }
}

export function definePane(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-pane')) customElements.define('imp-pane', ImpPane);
}
definePane();
