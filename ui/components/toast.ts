// <imp-toast> + toast() — Top-Layer non-stealing stack (<=3), pause, undo, swipe & safeWorkRect (ui/SPEC.md §7.3 #38).
import type { UndoStack } from '../core/doors';
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { resolveSafeWorkRect } from '../core/floating';
import { attachDrag, projectSnap } from '../core/gesture';
import { hapticTick, isReducedMotion, presence, spring } from '../core/motion';
import { attachPress } from '../core/press';

export type ToastTone = 'neutral' | 'info' | 'ok' | 'warn' | 'danger';
export type ToastDismissReason = 'timeout' | 'close-button' | 'swipe' | 'action' | 'undo' | 'evict' | 'programmatic';
export interface ToastAction { readonly label: string; readonly onAction: () => void | Promise<void>; }
export interface ToastOptions {
  readonly title?: string; readonly message?: string; readonly description?: string; readonly tone?: ToastTone;
  readonly durationMs?: number; readonly duration?: number; readonly action?: string | ToastAction; readonly onAction?: () => void | Promise<void>;
  readonly undo?: boolean | (() => void | Promise<void>); readonly undoLabel?: string; readonly undoStack?: UndoStack; readonly maxVisible?: number; readonly document?: Document;
}
export type ShowToastOptions = ToastOptions;
export const [DEFAULT_TOAST_DURATION_MS, MIN_TOAST_DURATION_MS, MAX_TOAST_DURATION_MS, MAX_VISIBLE_TOASTS] = [6000, 150, 60_000, 3];
export function clampToastDuration(raw: unknown): number {
  const n = typeof raw === 'number' ? raw : typeof raw === 'string' && raw.trim() !== '' ? Number(raw) : NaN;
  if (n === 0 || n === Number.POSITIVE_INFINITY) return 0;
  return !Number.isFinite(n) || n < 0 ? DEFAULT_TOAST_DURATION_MS : Math.min(MAX_TOAST_DURATION_MS, Math.max(MIN_TOAST_DURATION_MS, Math.round(n)));
}

const TONES: ReadonlySet<string> = new Set(['neutral', 'info', 'ok', 'warn', 'danger']);
const regions = new WeakMap<Document, { el: HTMLDivElement; ac: AbortController }>();
const topOn = (el: HTMLElement): void => { try { if (el.showPopover && !el.matches(':popover-open')) el.showPopover(); } catch { /* noop */ } };
const topOff = (el: HTMLElement): void => { try { if (el.hidePopover && el.matches(':popover-open')) el.hidePopover(); } catch { /* noop */ } };
const isEsc = (e: KeyboardEvent): boolean => e.key === 'Escape' && !e.defaultPrevented && !e.isComposing && e.keyCode !== 229 && !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey;
const isRtl = (el: HTMLElement): boolean => (el.closest('[dir]')?.getAttribute('dir')?.toLowerCase() ?? el.ownerDocument.defaultView?.getComputedStyle?.(el).direction) === 'rtl';
const pruneReg = (p: HTMLElement | null, doc: Document): void => { if (p?.hasAttribute('data-imp-toast-region') && !p.querySelector('imp-toast')) { regions.get(doc)?.ac.abort(); regions.delete(doc); topOff(p); p.remove(); } };
const syncInset = (el: HTMLDivElement): void => {
  const [win, r, rtl] = [el.ownerDocument.defaultView, resolveSafeWorkRect(el), isRtl(el)];
  const [w, s, e] = [win?.innerWidth ?? r.right, rtl ? (win?.innerWidth ?? r.right) - r.right : r.left, rtl ? r.left : (win?.innerWidth ?? r.right) - r.right];
  el.style.setProperty('--_toast-t', `${Math.max(0, Math.round(r.top))}px`);
  el.style.setProperty('--_toast-s', `${Math.max(0, Math.round(Math.min(w, s)))}px`);
  el.style.setProperty('--_toast-e', `${Math.max(0, Math.round(Math.min(w, e)))}px`);
};
function ensureRegion(doc: Document): HTMLDivElement {
  let s = regions.get(doc);
  if (!s || !s.el.isConnected) {
    s?.ac.abort();
    const [el, ac] = [doc.createElement('div'), new AbortController()];
    el.className = 'imp-toast-region'; el.setAttribute('popover', 'manual'); el.setAttribute('role', 'region');
    el.setAttribute('aria-label', 'Notifications'); el.setAttribute('data-imp-toast-region', ''); el.setAttribute('data-focus-live', 'toast'); el.dataset['focusLayer'] = 'toast';
    doc.body.appendChild(el);
    const upd = (): void => syncInset(el), opts = { passive: true, signal: ac.signal };
    doc.addEventListener('imp-safe-rect-change', upd, opts); doc.defaultView?.addEventListener('resize', upd, opts); doc.defaultView?.visualViewport?.addEventListener('resize', upd, opts);
    s = { el, ac }; regions.set(doc, s);
  }
  syncInset(s.el); if (!s.el.contains(doc.activeElement)) topOff(s.el); topOn(s.el);
  return s.el;
}
const mkSig = () => { let v = false; const s = new Set<(b: boolean) => void>(); return { get value() { return v; }, peek: () => v, set(n: boolean) { if (v !== n) { v = n; s.forEach((f) => f(v)); } }, subscribe(f: (b: boolean) => void) { s.add(f); return () => { s.delete(f); }; } }; };
const upgrade = (el: object, ks: readonly string[]): void => { const r = el as Record<string, unknown>; for (const k of ks) if (Object.prototype.hasOwnProperty.call(r, k)) { const v = r[k]; delete r[k]; r[k] = v; } };

export class ImpToast extends HTMLElement {
  static readonly observedAttributes = ['tone', 'action', 'undo', 'duration', 'message', 'description'] as const;
  private _els: { msg: HTMLSpanElement; desc: HTMLSpanElement; undo: HTMLButtonElement; act: HTMLButtonElement; close: HTMLButtonElement } | null = null;
  private _onAct: (() => void | Promise<void>) | null = null; private _onUndo: (() => void | Promise<void>) | null = null;
  private _undoLbl = 'Undo'; private _dur = DEFAULT_TOAST_DURATION_MS; private _rem = DEFAULT_TOAST_DURATION_MS;
  private _t0 = 0; private _reps = 1; private _hov = false; private _foc = false; private _done = false; private _sync = false;
  private _ac: AbortController | null = null; private _drv: DrivableHandle | null = null;
  private _tm: ReturnType<typeof setTimeout> | null = null; private _prior: HTMLElement | null = null; private _reg: HTMLElement | null = null;
  private readonly _sig = mkSig();

  get tone(): ToastTone { const t = this.getAttribute('tone') ?? 'neutral'; return TONES.has(t) ? (t as ToastTone) : 'neutral'; } set tone(v: ToastTone) { this.setAttribute('tone', v); }
  get message(): string { return this.getAttribute('message') ?? ''; } set message(v: string) { this.setAttribute('message', v ?? ''); }
  get description(): string { return this.getAttribute('description') ?? ''; } set description(v: string) { if (v) this.setAttribute('description', v); else this.removeAttribute('description'); }
  get action(): string { return this.getAttribute('action') ?? ''; } set action(v: string) { if (v) this.setAttribute('action', v); else this.removeAttribute('action'); }
  get undo(): boolean { return this.hasAttribute('undo'); } set undo(v: boolean) { this.toggleAttribute('undo', Boolean(v)); }
  get undoLabel(): string { return this._undoLbl; } set undoLabel(v: string) { this._undoLbl = v || 'Undo'; this._syncUi(); }
  get duration(): number { return this._dur; }
  set duration(v: number) {
    this._dur = clampToastDuration(v); this._sync = true; this.setAttribute('duration', String(this._dur)); this._sync = false;
    if (this._ac) { this._stop(); this._rem = this._dur; this._arm(); this._drv?.bumpEpoch(); }
  }
  get onAction(): (() => void | Promise<void>) | null { return this._onAct; } set onAction(v: (() => void | Promise<void>) | null) { this._onAct = v; }
  get onUndo(): (() => void | Promise<void>) | null { return this._onUndo; } set onUndo(v: (() => void | Promise<void>) | null) { this._onUndo = v; if (v && !this.undo) this.undo = true; this._syncUi(); }
  get repeatCount(): number { return this._reps; } get dismissed(): boolean { return this._done; }
  get paused(): boolean { return this._hov || this._foc || this.contains(this.ownerDocument.activeElement); }

  connectedCallback(): void {
    upgrade(this, ['tone', 'message', 'description', 'action', 'undo', 'undoLabel', 'duration', 'onAction', 'onUndo']);
    if (this.hasAttribute('duration')) this._dur = clampToastDuration(this.getAttribute('duration'));
    this._ac?.abort(); const ac = (this._ac = new AbortController());
    this._done = false; this.dataset['focusLayer'] = 'toast';
    this._reg = this.parentElement?.hasAttribute('data-imp-toast-region') ? this.parentElement : null;
    this._buildDom(ac.signal);
    let axis: 'x' | 'y' | null = null;
    const sp = spring(0, { preset: 'snappy', root: this, signal: ac.signal,
      effects: () => { const [s, y] = [isRtl(this) ? -1 : 1, axis === 'y']; return [{ element: this, transform: (v) => y ? `translate3d(0, ${Math.round(v * 100) / 100}px, 0)` : `translate3d(${Math.round(s * v * 100) / 100}px, 0, 0)` }]; },
      onUpdate: (v) => { const y = axis === 'y'; this.style.setProperty(y ? '--_toast-y' : '--_toast-x', `${Math.round((y || !isRtl(this) ? v : -v) * 100) / 100}px`); this.style.setProperty(y ? '--_toast-x' : '--_toast-y', '0px'); },
    });
    attachDrag(this, { signal: ac.signal, role: 'sortable', axis: 'both', canStart: (e) => !(e.target instanceof Element && e.target.closest('button')), onFrame: (f) => {
      if (this._done) return;
      if (f.phase === 'start') { axis = Math.abs(f.vy) > Math.abs(f.vx) ? 'y' : Math.abs(f.vx) > Math.abs(f.vy) ? 'x' : null; this._pause(); sp.stop(); sp.set(0); this.dataset['dragging'] = ''; return; }
      if (f.phase === 'move') { axis ??= Math.abs(f.dy) > Math.abs(f.dx) ? 'y' : 'x'; sp.set(axis === 'y' ? (f.dy < 0 ? f.dy : f.dy * 0.25) : f.inlineDx); return; }
      delete this.dataset['dragging'];
      const glide = (to: number, vel?: number): void => { this.dataset['swiping'] = ''; void sp.retarget(to, vel !== undefined ? { velocity: vel } : undefined).then(() => { delete this.dataset['swiping']; }); };
      if (f.phase === 'cancel') { glide(0); this._arm(); return; }
      axis ??= Math.abs(f.dy) > Math.abs(f.dx) || Math.abs(f.vy) > Math.abs(f.vx) ? 'y' : 'x';
      if (axis === 'y') { const h = Math.max(56, this.offsetHeight || 56); if (f.dy < -Math.min(36, h * 0.4) || (f.vy < -0.35 && f.dy <= 0)) { if (!isReducedMotion(this)) glide(-Math.max(h + 24, 96), f.vy); this.dismiss('swipe'); } else { glide(0, f.vy); this._arm(); } return; }
      const [w, iv] = [Math.max(180, this.offsetWidth || 280), isRtl(this) ? -f.vx : f.vx];
      const hit = projectSnap(f.inlineDx, iv, [-w, 0, w]);
      if (hit !== 0 && (Math.abs(f.inlineDx) > w * 0.3 || Math.abs(iv) > 0.5)) { if (!isReducedMotion(this)) glide(hit, iv); this.dismiss('swipe'); } else { glide(0, iv); this._arm(); }
    } });
    this.addEventListener('pointerenter', () => { this._hov = true; this._pause(); }, { signal: ac.signal });
    this.addEventListener('pointerleave', () => { this._hov = false; this._arm(); }, { signal: ac.signal });
    this.addEventListener('focusin', (e) => { if (!this._foc && e.relatedTarget instanceof HTMLElement) this._prior = e.relatedTarget; this._foc = true; this._pause(); }, { signal: ac.signal });
    this.addEventListener('focusout', (e) => { if (!(e.relatedTarget instanceof Node && this.contains(e.relatedTarget))) { this._foc = false; this._arm(); } }, { signal: ac.signal });
    this.addEventListener('keydown', (e) => { if (isEsc(e)) { e.preventDefault(); e.stopPropagation(); this.dismiss(); } }, { signal: ac.signal });
    this._sig.set(false);
    presence(this, this._sig, { keepAlive: true, signal: ac.signal, onExited: () => { if (this._done) this.remove(); } });
    this._drv = attachDrivable(this, {
      kind: 'toast', label: () => this.message || 'Notification',
      state: () => ({ tone: this.tone, paused: this.paused, duration: this._dur, repeatCount: this._reps, hasUndo: this.undo, hasAction: Boolean(this.action) }),
      commands: [
        { id: 'toast.dismiss', title: 'Dismiss toast', description: 'Dismisses notification', door: 'two-way', capabilities: ['ui.navigate'], run: () => { this.dismiss(); return { value: true }; } },
        { id: 'toast.undo', title: 'Undo', description: 'Runs toast undo action', door: 'two-way', capabilities: ['ui.select'], run: () => ({ value: this.triggerUndo() }) },
      ],
    }, { signal: ac.signal });
    this._sig.set(true); this._rem = this._dur; this._arm();
  }

  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void { this._stop(); this._ac?.abort(); this._ac = null; const r = this._reg; this._reg = null; pruneReg(r, this.ownerDocument); }
  attributeChangedCallback(n: string, o: string | null, v: string | null): void {
    if (o === v || !this._ac || this._sync) return;
    if (n === 'duration') { this._dur = clampToastDuration(v); this._stop(); this._rem = this._dur; this._arm(); } else this._syncUi();
    this._drv?.bumpEpoch();
  }

  bumpDuplicate(dur?: number): void {
    this._reps++; this.dataset['repeatCount'] = String(this._reps);
    if (dur !== undefined) this._dur = clampToastDuration(dur);
    this._stop(); this._rem = this._dur; this._arm(); this._drv?.bumpEpoch();
  }
  triggerAction(): boolean {
    if (this._done || !this.action) return false;
    this.dispatchEvent(new CustomEvent('imp-action', { detail: { id: 'action', kind: 'action', label: this.action }, bubbles: true, composed: true }));
    void this._onAct?.(); this.dismiss('action'); return true;
  }
  triggerUndo(): boolean {
    if (this._done || !this.undo) return false;
    hapticTick('selection');
    this.dispatchEvent(new CustomEvent('imp-action', { detail: { id: 'undo', kind: 'undo', label: this._undoLbl }, bubbles: true, composed: true }));
    void this._onUndo?.(); this.dismiss('undo'); return true;
  }
  dismiss(reason: ToastDismissReason = 'programmatic'): void {
    if (this._done) return;
    this._done = true; this._stop();
    const had = this.contains(this.ownerDocument.activeElement);
    this._sig.set(false);
    if (had && this._prior?.isConnected) this._prior.focus({ preventScroll: true });
    for (const ev of ['imp-close', 'imp-dismiss'] as const) this.dispatchEvent(new CustomEvent(ev, { detail: { reason }, bubbles: true, composed: true }));
  }

  private _buildDom(sig: AbortSignal): void {
    if (!this._els) {
      const doc = this.ownerDocument;
      if (!this.message && (this.textContent ?? '').trim()) this.setAttribute('message', (this.textContent ?? '').trim());
      const [copy, msg, desc, acts] = [doc.createElement('span'), doc.createElement('span'), doc.createElement('span'), doc.createElement('span')];
      copy.className = 'imp-toast-copy'; msg.className = 'imp-toast-msg'; desc.className = 'imp-toast-desc'; acts.className = 'imp-toast-actions';
      const mkBtn = (cls: string, kind?: string): HTMLButtonElement => { const b = doc.createElement('button'); b.type = 'button'; b.className = cls; if (kind) b.dataset['kind'] = kind; return b; };
      const [undo, act, close] = [mkBtn('imp-toast-btn', 'undo'), mkBtn('imp-toast-btn', 'action'), mkBtn('imp-toast-close')];
      close.setAttribute('aria-label', 'Dismiss'); close.textContent = '×';
      copy.append(msg, desc); acts.append(undo, act, close); this.replaceChildren(copy, acts);
      this._els = { msg, desc, undo, act, close };
    }
    attachPress(this._els.undo, { signal: sig, onPress: () => { this.triggerUndo(); } });
    attachPress(this._els.act, { signal: sig, onPress: () => { this.triggerAction(); } });
    attachPress(this._els.close, { signal: sig, onPress: () => this.dismiss('close-button') });
    this._syncUi();
  }
  private _syncUi(): void {
    if (!this._els) return;
    const loud = this.tone === 'danger';
    this.setAttribute('role', loud ? 'alert' : 'status'); this.setAttribute('aria-live', loud ? 'assertive' : 'polite'); this.setAttribute('aria-atomic', 'true');
    this._els.msg.textContent = this.message;
    this._els.desc.textContent = this.description; this._els.desc.hidden = !this.description;
    this._els.undo.textContent = this._undoLbl; this._els.undo.hidden = !this.undo;
    this._els.act.textContent = this.action; this._els.act.hidden = !this.action;
  }
  private _stop(): void { if (this._tm !== null) { clearTimeout(this._tm); this._tm = null; } }
  private _pause(): void { if (this._tm !== null) { this._stop(); this._rem = Math.max(1, this._rem - (performance.now() - this._t0)); } }
  private _arm(): void { if (!this._done && !this.paused && this._tm === null && this._dur > 0) { this._t0 = performance.now(); this._tm = setTimeout(() => { this._tm = null; this.dismiss('timeout'); }, Math.max(1, this._rem)); } }
}

const applyOpts = (el: ImpToast, o: ToastOptions, dur: number | undefined, reset: boolean): void => {
  const [al, af] = typeof o.action === 'object' && o.action ? [o.action.label, o.action.onAction] : [o.action ?? '', o.onAction ?? null];
  el.tone = o.tone ?? 'neutral'; el.message = o.title ?? o.message ?? ''; if (reset || o.description) el.description = o.description ?? '';
  if (reset || af) el.onAction = af; if (reset || al) el.action = al; if (reset || o.undoLabel) el.undoLabel = o.undoLabel || 'Undo';
  if (typeof o.undo === 'function') { el.undo = true; el.onUndo = o.undo; } else if (o.undo === true) { if (reset) el.onUndo = null; el.undo = true; }
  else if (o.undoStack && o.undoStack.humanEntries().length > 0) { const st = o.undoStack; el.undo = true; el.onUndo = () => { void Promise.resolve(st.undo()).catch(() => {}); }; }
  else if (reset) { el.onUndo = null; el.undo = false; }
  if (dur !== undefined) el.duration = dur;
};
export function toast(options: ToastOptions | string): ImpToast {
  const [o, doc] = [typeof options === 'string' ? { title: options } : options, (typeof options === 'string' ? undefined : options.document) ?? document];
  const [reg, msg, desc, tone] = [ensureRegion(doc), o.title ?? o.message ?? '', o.description ?? '', o.tone ?? 'neutral'];
  const actLbl = typeof o.action === 'object' && o.action ? o.action.label : (o.action ?? ''), dur = o.durationMs !== undefined ? o.durationMs : o.duration;
  const active = Array.from(reg.querySelectorAll<ImpToast>('imp-toast')).filter((t) => !t.dismissed);
  const dup = !o.undo && !o.undoStack && !actLbl ? active.find((t) => t.tone === tone && t.message === msg && t.description === desc && !t.undo && !t.action) : undefined;
  if (dup) { dup.bumpDuplicate(dur); return dup; }
  const cap = Number.isFinite(o.maxVisible) ? Math.max(1, Math.floor(o.maxVisible!)) : MAX_VISIBLE_TOASTS;
  while (active.length >= cap) active.shift()?.dismiss('evict');
  const el = doc.createElement('imp-toast') as ImpToast; applyOpts(el, o, dur, false);
  (reg.isConnected ? reg : ensureRegion(doc)).appendChild(el); return el;
}
export const showToast = toast;
export interface WorkingToastScope { emit(o: ToastOptions): ImpToast | null; open(title: string, description?: string): ImpToast | null; settle(el: ImpToast | null, o: ToastOptions): void; dismiss(el: ImpToast | null): void; clear(): void; }
export function createWorkingToasts(doc: Document, signal?: AbortSignal, notify?: (o: ToastOptions) => void): WorkingToastScope {
  const owners = new Map<ImpToast, number>(); let armed = false;
  const drop = (el: ImpToast): void => { if (!el.dismissed) try { el.dismiss(); } catch { /* noop */ } };
  const arm = (on: boolean): void => { if (signal && armed !== on) { armed = on; if (on) signal.addEventListener('abort', clear, { once: true }); else signal.removeEventListener('abort', clear); } };
  const clear = (): void => { for (const el of owners.keys()) drop(el); owners.clear(); arm(false); };
  const rel = (el: ImpToast): number => { const c = owners.get(el) ?? 0; if (c <= 1) { owners.delete(el); if (!owners.size) arm(false); return 0; } owners.set(el, c - 1); return c - 1; };
  const emit = (o: ToastOptions): ImpToast | null => { if (signal?.aborted) return null; if (notify) { notify(o); return null; } if (!doc?.body) return null; try { return toast({ ...o, document: doc }); } catch { return null; } };
  const open = (title: string, description?: string): ImpToast | null => { const el = emit({ title, ...(description ? { description } : {}), tone: 'info', durationMs: 0 }); if (!el || (el.repeatCount !== 1 && !owners.has(el))) return null; owners.set(el, (owners.get(el) ?? 0) + 1); arm(true); return el; };
  const settle = (el: ImpToast | null, o: ToastOptions): void => {
    if (!el) { emit(o); return; } const rem = rel(el), tone = o.tone ?? 'neutral';
    if (signal?.aborted || !doc?.body) { if (!rem) drop(el); return; }
    if (rem > 0) { emit(o); return; } if (el.dismissed || !el.isConnected) { if (tone === 'danger' || tone === 'warn') emit(o); return; }
    if (el.repeatCount > 1) { drop(el); emit(o); return; }
    try { applyOpts(el, o, o.durationMs ?? o.duration ?? DEFAULT_TOAST_DURATION_MS, true); } catch { emit(o); }
  };
  return { emit, open, settle, dismiss: (el) => { if (el && !rel(el)) drop(el); }, clear };
}
export function clearToasts(doc: Document = document): void {
  const reg = doc.querySelector<HTMLElement>('[data-imp-toast-region]'); if (!reg) return;
  for (const t of Array.from(reg.querySelectorAll<ImpToast>('imp-toast'))) t.dismiss(); regions.get(doc)?.ac.abort(); regions.delete(doc); topOff(reg); reg.remove();
}
if (typeof customElements !== 'undefined' && !customElements.get('imp-toast')) customElements.define('imp-toast', ImpToast);
