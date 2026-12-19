// <imp-error-boundary> — Per-scope BoundaryOwner fault quarantine with recoverable <imp-state-card> (ui/SPEC.md §§4.2, 7.3 #44).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { announce } from '../core/focus';
import { attachPress } from '../core/press';
import { type BoundaryOwner, type EffectScope, createScope } from '../core/reactive';
import { type ImpStateCard, defineStateCard } from './state_card';

export interface BoundaryRenderContext { readonly owner: BoundaryOwner; readonly signal: AbortSignal; }
export type BoundaryRender = (ctx: BoundaryRenderContext) => Node | void;
const FOCUSABLE = 'button:not([disabled]),a[href],input:not([disabled]),select:not([disabled]),textarea:not([disabled]),[tabindex]:not([tabindex="-1"])';
let seq = 0;

export function formatBoundaryError(err: unknown): { readonly message: string; readonly detail: string } {
  if (err instanceof Error) {
    const message = err.message.trim() || err.name || 'Unexpected error';
    const header = `${err.name || 'Error'}: ${message}`;
    const stack = typeof err.stack === 'string' && err.stack.trim() ? err.stack.trim() : header;
    return { message, detail: stack.startsWith(err.name) ? stack : `${header}\n${stack}` };
  }
  const text = typeof err === 'string' && err.trim() ? err.trim() : err == null ? 'Unexpected error' : String(err);
  return { message: text, detail: text };
}

export class ImpErrorBoundary extends HTMLElement {
  static readonly observedAttributes = ['fallback-title', 'scope', 'title'] as const;
  private readonly _id = `boundary-${++seq}`;
  private _ac: AbortController | null = null; private _runAc: AbortController | null = null;
  private _scope: EffectScope | null = null; private _drv: DrivableHandle | null = null;
  private _owner: BoundaryOwner = this._newOwner();
  private _content: HTMLDivElement | null = null; private _card: ImpStateCard | null = null;
  private _details: HTMLDetailsElement | null = null; private _pre: HTMLPreElement | null = null;
  private _retryBtn: HTMLButtonElement | null = null; private _render: BoundaryRender | null = null;
  private _error: unknown = undefined; private _tripped = false; private _title = '';
  onError: ((error: unknown, scope: string) => void) | null = null;
  onRetry: (() => void) | null = null;
  onReset: (() => void) | null = null;

  get fallbackTitle(): string { return this.getAttribute('fallback-title') || this._title || 'Something went wrong'; }
  set fallbackTitle(v: string) { if (v) this.setAttribute('fallback-title', v); else this.removeAttribute('fallback-title'); }
  override get title(): string { return this.fallbackTitle; }
  override set title(v: string) { this._title = v ?? ''; if (this.hasAttribute('title')) this.removeAttribute('title'); this._sync(); }
  get scope(): string { return this.getAttribute('scope') ?? ''; }
  set scope(v: string) { if (v) this.setAttribute('scope', v); else this.removeAttribute('scope'); }
  get hasError(): boolean { return this._tripped; }
  get error(): unknown { return this._error; }
  set error(v: unknown) { if (v == null) { if (this._tripped) this.reset(); } else this.capture(v); }
  get owner(): BoundaryOwner { return this._owner; }

  connectedCallback(): void {
    defineStateCard();
    for (const k of ['fallbackTitle', 'scope', 'title', 'onError', 'onRetry', 'onReset', 'error'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const r = this as unknown as Record<string, unknown>, v = r[k]; delete r[k]; r[k] = v; }
    }
    if (this.hasAttribute('title')) { this._title = this.getAttribute('title') ?? ''; this.removeAttribute('title'); }
    this._ac?.abort(); const ac = (this._ac = new AbortController()), doc = this.ownerDocument;
    if (!this._content) {
      const kids = Array.from(this.childNodes);
      const box = (this._content = Object.assign(doc.createElement('div'), { className: 'imp-eb-content' }));
      box.dataset['part'] = 'content'; box.append(...kids);
      const card = (this._card = doc.createElement('imp-state-card') as ImpStateCard);
      card.kind = 'error'; card.hidden = true; card.dataset['part'] = 'fallback';
      const det = (this._details = Object.assign(doc.createElement('details'), { className: 'imp-eb-details' })); det.dataset['part'] = 'details';
      const sum = Object.assign(doc.createElement('summary'), { className: 'imp-eb-summary', textContent: 'Diagnostic details' });
      const pre = (this._pre = Object.assign(doc.createElement('pre'), { className: 'imp-eb-stack' }));
      det.append(sum, pre);
      const acts = doc.createElement('div'); acts.dataset['slot'] = 'actions';
      const btn = (this._retryBtn = Object.assign(doc.createElement('button'), { type: 'button' as const, className: 'imp-eb-retry', textContent: 'Retry' }));
      btn.dataset['part'] = 'retry'; acts.appendChild(btn);
      card.append(det, acts); this.append(box, card);
    }
    attachPress(this._retryBtn!, { signal: ac.signal, disabled: () => !this._tripped, onPress: () => this.reset() });
    this.addEventListener('imp-error', (ev: Event) => {
      if (this._card && ev.target instanceof Node && this._card.contains(ev.target)) return;
      ev.stopPropagation(); ev.preventDefault();
      const raw = ev instanceof CustomEvent ? (ev.detail as { error?: unknown } | null)?.error ?? ev.detail : undefined;
      this.capture(raw ?? new Error('Unhandled component error'));
    }, { signal: ac.signal });
    this._drv = attachDrivable(this, {
      kind: 'error-boundary', label: () => this.scope || this.fallbackTitle,
      state: () => ({ hasError: this._tripped, scope: this.scope, message: this._tripped ? formatBoundaryError(this._error).message : null }),
      commands: [{ id: 'error_boundary.reset', title: 'Reset boundary', description: 'Clears error and retries mounting', door: 'two-way', capabilities: ['ui.navigate'],
        run: () => { if (!this._tripped) return false; this.reset(); return !this._tripped; } }],
    }, { signal: ac.signal });
    if (this._render && !this._tripped && !this._runAc) this._mountRender();
    this._sync();
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void { this._disposeRun(); this._ac?.abort(); this._ac = null; this._drv = null; }
  attributeChangedCallback(n: string, o: string | null, v: string | null): void {
    if (o === v || !this._ac) return;
    if (n === 'title' && v !== null) { this._title = v; this.removeAttribute('title'); }
    this._sync(); this._drv?.bumpEpoch();
  }

  mount(render: BoundaryRender): void {
    this._render = render; this._tripped = false; this._error = undefined;
    if (this._ac) { this._mountRender(); this._sync(); this._drv?.bumpEpoch(); }
  }
  capture(error: unknown): void {
    this._disposeRun(); this._tripped = true; this._error = error;
    if (this._render && this._content) this._content.replaceChildren();
    if (this._details) this._details.open = false;
    this._sync(); this._drv?.bumpEpoch();
    try { this.onError?.(error, this.scope); } catch { /* isolate faulty reporter */ }
  }
  reset(): void {
    const hadFocus = Boolean(this._card && this._card.contains(this.ownerDocument.activeElement));
    this._disposeRun(); this._tripped = false; this._error = undefined; this._owner = this._newOwner();
    try { this.onReset?.(); this.onRetry?.(); } catch (err) { this.capture(err); return; }
    if (this._render && this._ac) this._mountRender();
    this._sync(); this._drv?.bumpEpoch();
    if (!this._tripped && this.isConnected) {
      if (hadFocus) this._content?.querySelector<HTMLElement>(FOCUSABLE)?.focus({ preventScroll: true });
      announce(`${this.scope || 'Section'} recovered`, 'polite', this.ownerDocument);
      this.dispatchEvent(new CustomEvent('imp-reset', { detail: { scope: this.scope }, bubbles: true, composed: true }));
    }
  }

  private _newOwner(): BoundaryOwner { return { id: this.scope || this._id, onError: (err: unknown) => this.capture(err) }; }
  private _disposeRun(): void { this._scope?.dispose(); this._scope = null; this._runAc?.abort(); this._runAc = null; }
  private _mountRender(): void {
    const fn = this._render, box = this._content; if (!fn || !box) return;
    this._disposeRun(); box.replaceChildren(); this._owner = this._newOwner();
    const rac = (this._runAc = new AbortController());
    const sc = (this._scope = createScope({ signal: rac.signal, owner: this._owner }));
    try { const node = sc.run(() => fn({ owner: this._owner, signal: rac.signal })); if (!this._tripped && node) box.appendChild(node); }
    catch (err) { this.capture(err); }
  }
  private _sync(): void {
    if (!this._content || !this._card || !this._pre) return;
    this.toggleAttribute('data-error', this._tripped);
    this._content.hidden = this._tripped; this._card.hidden = !this._tripped;
    if (this._tripped) {
      const { message, detail } = formatBoundaryError(this._error), sc = this.scope;
      this._card.title = sc ? `${this.fallbackTitle} (${sc})` : this.fallbackTitle;
      this._card.description = message; this._pre.textContent = detail;
    }
  }
}

export function defineErrorBoundary(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-error-boundary')) customElements.define('imp-error-boundary', ImpErrorBoundary);
}
defineErrorBoundary();
