// <imp-confirm-gate> — Human-only one-way confirmation over <imp-dialog> per doors.ts contract (clients/web/SPEC.md).
import { type ConfirmIntent, type ConfirmSeal, type DoorClass, sealConfirmHandler } from '../core/doors';
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { isElementVisible, pushFocusScope } from '../core/focus';
import { escapeApprovalText } from '../core/format';
import { attachPress } from '../core/press';
import { type ImpBadge, defineBadge } from './badge';
import { ImpDialog } from './dialog';
import { type ImpIcon, defineIcon } from './icon';

export type ConfirmGateTone = 'warn' | 'danger';
export type ConfirmGateVariant = 'modal' | 'inline';
export const CONFIRM_GUARD_MS = 350;

export interface ConfirmGateOptions {
  readonly title: string; readonly description: string; readonly confirmLabel?: string; readonly cancelLabel?: string;
  readonly tone?: ConfirmGateTone; readonly requireMatch?: string; readonly reversibility?: DoorClass; readonly variant?: ConfirmGateVariant;
  readonly guardMs?: number; readonly requireTrusted?: boolean; readonly intent?: ConfirmIntent;
  readonly onConfirm?: () => void | boolean | Promise<void | boolean>; readonly onCancel?: () => void;
  readonly signal?: AbortSignal; readonly host?: HTMLElement;
}
let seq = 0;

export class ImpConfirmGate extends HTMLElement {
  static readonly observedAttributes = ['open', 'title', 'description', 'confirm-label', 'cancel-label', 'tone', 'require-match', 'reversibility', 'variant', 'guard-ms'] as const;
  private _ac: AbortController | null = null; private _scopeAc: AbortController | null = null;
  private _drv: DrivableHandle | null = null; private _dlg: ImpDialog | null = null;
  private _panel: HTMLDivElement | null = null; private _inlineTitle: HTMLDivElement | null = null;
  private _inlineDesc: HTMLParagraphElement | null = null; private _doorBadge: ImpBadge | null = null;
  private _provBadge: ImpBadge | null = null; private _dl: HTMLDListElement | null = null;
  private _matchWrap: HTMLDivElement | null = null; private _matchLbl: HTMLLabelElement | null = null;
  private _input: HTMLInputElement | null = null; private _errEl: HTMLParagraphElement | null = null;
  private _cancelBtn: HTMLButtonElement | null = null; private _confirmBtn: HTMLButtonElement | null = null;
  private _opener: HTMLElement | null = null; private _guardTimer: ReturnType<typeof setTimeout> | null = null;
  private _intent: ConfirmIntent | null = null; private _title = '';
  private _pending = false; private _guarded = false; private _syncing = false; private _lastTrusted = false; private _runId = 0;
  private _resolver: ((ok: boolean) => void) | null = null;
  requireTrusted = true; onConfirm: (() => void | boolean | Promise<void | boolean>) | null = null; onCancel: (() => void) | null = null;

  get open(): boolean { return this.hasAttribute('open'); }
  set open(v: boolean) { this._setOpen(Boolean(v), 'programmatic'); }
  override get title(): string { return this._intent?.title ?? (this._title || (this.getAttribute('title') ?? '')); }
  override set title(v: string) { this._title = v ?? ''; if (this.hasAttribute('title')) this.removeAttribute('title'); this._sync(); }
  get description(): string { return this._intent?.summary ?? (this.getAttribute('description') ?? ''); }
  set description(v: string) { if (v) this.setAttribute('description', v); else this.removeAttribute('description'); }
  get confirmLabel(): string { return this._intent?.actionLabel ?? (this.getAttribute('confirm-label') || 'Confirm'); }
  set confirmLabel(v: string) { if (v) this.setAttribute('confirm-label', v); else this.removeAttribute('confirm-label'); }
  get cancelLabel(): string { return this.getAttribute('cancel-label') || 'Cancel'; }
  set cancelLabel(v: string) { if (v) this.setAttribute('cancel-label', v); else this.removeAttribute('cancel-label'); }
  get tone(): ConfirmGateTone { return (this._intent?.tone ?? this.getAttribute('tone')) === 'danger' ? 'danger' : 'warn'; }
  set tone(v: ConfirmGateTone) { this.setAttribute('tone', v === 'danger' ? 'danger' : 'warn'); }
  get requireMatch(): string { return this.getAttribute('require-match') ?? ''; }
  set requireMatch(v: string) { if (v) this.setAttribute('require-match', v); else this.removeAttribute('require-match'); }
  get reversibility(): DoorClass { const r = this.getAttribute('reversibility'); return this._intent ? 'one-way' : (r === 'two-way' || r === 'read' ? r : 'one-way'); }
  set reversibility(v: DoorClass) { this.setAttribute('reversibility', v); }
  get variant(): ConfirmGateVariant { return this.getAttribute('variant') === 'inline' ? 'inline' : 'modal'; }
  set variant(v: ConfirmGateVariant) { this.setAttribute('variant', v === 'inline' ? 'inline' : 'modal'); }
  get guardMs(): number { const raw = Number(this.getAttribute('guard-ms')), base = Number.isFinite(raw) && raw >= 0 ? raw : 0; return this._intent ? Math.max(CONFIRM_GUARD_MS, base) : base; }
  set guardMs(v: number) { if (Number.isFinite(v) && v >= 0) this.setAttribute('guard-ms', String(Math.round(v))); else this.removeAttribute('guard-ms'); }
  get intent(): ConfirmIntent | null { return this._intent; }
  set intent(v: ConfirmIntent | null) { this._intent = v; if (this._errEl) { this._errEl.textContent = ''; this._errEl.hidden = true; } if (this.open && this._ac) this._armGuard(); this._sync(); this._drv?.bumpEpoch(); }
  get pending(): boolean { return this._pending; }
  get guarded(): boolean { return this._guarded; }
  get matchValue(): string { return this._input?.value ?? ''; }
  get matchSatisfied(): boolean { const req = this.requireMatch; return req === '' || this.matchValue === req; }

  connectedCallback(): void {
    defineBadge(); defineIcon(); void ImpDialog;
    for (const k of ['title', 'description', 'confirmLabel', 'cancelLabel', 'tone', 'requireMatch', 'reversibility', 'variant', 'guardMs', 'requireTrusted', 'intent', 'onConfirm', 'onCancel', 'open'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const r = this as unknown as Record<string, unknown>, v = r[k]; delete r[k]; r[k] = v; }
    }
    if (this.hasAttribute('title')) { this._title = this.getAttribute('title') ?? ''; this.removeAttribute('title'); }
    this._ac?.abort(); const ac = (this._ac = new AbortController());
    this._buildDom(ac.signal);
    // Security invariant (clients/web/SPEC.md): human-only gate exposes zero approve/confirm command.
    this._drv = attachDrivable(this, {
      kind: 'confirm-gate', label: () => this.title || 'Confirm action',
      state: () => ({ open: this.open, tone: this.tone, reversibility: this.reversibility, variant: this.variant, pending: this._pending, requiresMatch: this.requireMatch !== '', matchSatisfied: this.matchSatisfied }),
      commands: [{ id: 'confirm_gate.cancel', title: 'Cancel confirmation', description: 'Cancels the open confirmation gate', door: 'two-way', capabilities: ['ui.navigate'],
        run: () => { if (!this.open || this._pending) return false; this.cancel(); return true; } }],
    }, { signal: ac.signal });
    if (this.open) this._onOpened(); else this._sync();
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void {
    this._runId++; this._pending = false; this._clearGuard();
    this._scopeAc?.abort(); this._scopeAc = null;
    const res = this._resolver; this._resolver = null;
    this._restoreOpener(); this._ac?.abort(); this._ac = null; this._drv = null; res?.(false);
  }
  attributeChangedCallback(n: string, o: string | null, v: string | null): void {
    if (o === v || !this._ac || this._syncing) return;
    if (n === 'title' && v !== null) { this._title = v; this.removeAttribute('title'); }
    if (n === 'open') { if (this.open) this._onOpened(); else this._onClosed('programmatic'); }
    this._sync(); this._drv?.bumpEpoch();
  }

  cancel(): void { if (!this._pending) this._setOpen(false, 'cancel'); }
  waitForDecision(): Promise<boolean> { const p = this._resolver; this._resolver = null; p?.(false); return new Promise<boolean>((r) => { this._resolver = r; }); }

  private _bindDlg(d: ImpDialog, s: AbortSignal): void {
    d.addEventListener('imp-open-change', (e) => e.stopPropagation(), { signal: s });
    d.addEventListener('imp-close', (e) => { e.stopPropagation(); if (this.open && !this._pending) this._setOpen(false, 'cancel'); }, { signal: s });
  }
  private _ensureDlg(): ImpDialog {
    if (!this._dlg) { this._dlg = Object.assign(this.ownerDocument.createElement('imp-dialog') as ImpDialog, { size: 'sm' as const }); if (this._ac) this._bindDlg(this._dlg, this._ac.signal); }
    return this._dlg;
  }
  private _openModalDlg(d: ImpDialog): void {
    d.open = true; this._scopeAc?.abort();
    const s = d.dialogElement, init = (): HTMLElement | null => (this.requireMatch && this._input ? this._input : this._cancelBtn);
    if (s) pushFocusScope(s, { layer: 'confirm', trap: true, modal: true, initialFocus: init, restoreFocus: false, signal: (this._scopeAc = new AbortController()).signal }); else init()?.focus({ preventScroll: true });
  }

  private _buildDom(sig: AbortSignal): void {
    const doc = this.ownerDocument;
    if (!this._panel) {
      const panel = (this._panel = Object.assign(doc.createElement('div'), { className: 'imp-cg-body' })); panel.dataset['part'] = 'body';
      const head = Object.assign(doc.createElement('div'), { className: 'imp-cg-inline-head' });
      const ic = Object.assign(doc.createElement('imp-icon') as ImpIcon, { name: 'shield-alert', className: 'imp-cg-icon' });
      this._inlineTitle = Object.assign(doc.createElement('div'), { className: 'imp-cg-inline-title' }); head.append(ic, this._inlineTitle);
      this._inlineDesc = Object.assign(doc.createElement('p'), { className: 'imp-cg-inline-desc' });
      const meta = Object.assign(doc.createElement('div'), { className: 'imp-cg-meta' }); meta.dataset['part'] = 'meta';
      this._doorBadge = Object.assign(doc.createElement('imp-badge') as ImpBadge, { dot: true });
      this._provBadge = Object.assign(doc.createElement('imp-badge') as ImpBadge, { variant: 'outline' as const, hidden: true });
      meta.append(this._doorBadge, this._provBadge);
      this._dl = Object.assign(doc.createElement('dl'), { className: 'imp-cg-details', hidden: true }); this._dl.dataset['part'] = 'details';
      const mw = (this._matchWrap = Object.assign(doc.createElement('div'), { className: 'imp-cg-match', hidden: true })), id = `imp-cg-m-${++seq}`;
      this._matchLbl = Object.assign(doc.createElement('label'), { className: 'imp-cg-label', htmlFor: id });
      const inp = (this._input = Object.assign(doc.createElement('input'), { type: 'text', id, className: 'imp-cg-input', autocomplete: 'off', spellcheck: false }));
      inp.dataset['part'] = 'match-input'; mw.append(this._matchLbl, inp);
      this._errEl = Object.assign(doc.createElement('p'), { className: 'imp-cg-error', hidden: true }); this._errEl.setAttribute('role', 'alert');
      const acts = Object.assign(doc.createElement('div'), { className: 'imp-cg-actions' }); acts.dataset['slot'] = 'actions';
      this._cancelBtn = Object.assign(doc.createElement('button'), { type: 'button' as const, className: 'imp-cg-cancel' }); this._cancelBtn.dataset['part'] = 'cancel';
      this._confirmBtn = Object.assign(doc.createElement('button'), { type: 'button' as const, className: 'imp-cg-confirm' }); this._confirmBtn.dataset['part'] = 'confirm';
      acts.append(this._cancelBtn, this._confirmBtn); panel.append(head, this._inlineDesc, meta, this._dl, mw, this._errEl, acts);
    }
    const [ok, cancel, inp] = [this._confirmBtn!, this._cancelBtn!, this._input!];
    const markTrust = (e: Event): void => { this._lastTrusted = e.isTrusted; };
    for (const ev of ['pointerup', 'click', 'keydown'] as const) ok.addEventListener(ev, markTrust, { capture: true, signal: sig });
    attachPress(cancel, { signal: sig, disabled: () => this._pending, onPress: () => this.cancel() });
    attachPress(ok, { signal: sig, disabled: () => this._pending || this._guarded || !this.matchSatisfied,
      onPress: () => { const tr = this._lastTrusted; this._lastTrusted = false; void this._tryConfirm(tr); } });
    inp.addEventListener('input', () => { this._syncControls(); this._drv?.bumpEpoch(); }, { signal: sig });
    inp.addEventListener('keydown', (e) => { if (e.key === 'Enter' && !e.repeat && !e.isComposing && e.keyCode !== 229) { e.preventDefault(); e.stopPropagation(); void this._tryConfirm(e.isTrusted); } }, { signal: sig });
    if (this._dlg) this._bindDlg(this._dlg, sig);
  }

  private _clearGuard(): void { if (this._guardTimer !== null) { clearTimeout(this._guardTimer); this._guardTimer = null; } this._guarded = false; }
  private _armGuard(): void {
    this._clearGuard(); const gms = this.guardMs;
    if (gms > 0) { this._guarded = true; this._guardTimer = setTimeout(() => { this._guardTimer = null; this._guarded = false; this._syncControls(); }, gms); }
  }
  private _restoreOpener(): void { const op = this._opener; this._opener = null; if (op && op.isConnected && isElementVisible(op)) op.focus({ preventScroll: true }); }

  private _onOpened(): void {
    const doc = this.ownerDocument;
    if (this.variant === 'modal' && doc.activeElement instanceof HTMLElement && !this.contains(doc.activeElement)) this._opener = doc.activeElement;
    if (this._input) this._input.value = '';
    if (this._errEl) { this._errEl.textContent = ''; this._errEl.hidden = true; }
    this._armGuard(); this._sync();
  }
  private _onClosed(reason: 'confirm' | 'cancel' | 'programmatic'): void {
    this._runId++; this._pending = false; this._clearGuard(); this._scopeAc?.abort(); this._scopeAc = null;
    if (this._dlg?.open) this._dlg.open = false;
    this._sync(); this._restoreOpener();
    const ok = reason === 'confirm';
    if (reason === 'cancel') { this.onCancel?.(); this.dispatchEvent(new CustomEvent('imp-cancel', { bubbles: true, composed: true })); }
    this.dispatchEvent(new CustomEvent('imp-open-change', { detail: { open: false }, bubbles: true, composed: true }));
    this.dispatchEvent(new CustomEvent('imp-close', { detail: { confirmed: ok, reason }, bubbles: true, composed: true }));
    const res = this._resolver; this._resolver = null; res?.(ok);
  }
  private _setOpen(next: boolean, reason: 'confirm' | 'cancel' | 'programmatic'): void {
    if (next === this.open) return;
    this._syncing = true; this.toggleAttribute('open', next); this._syncing = false;
    if (this._ac) {
      if (next) { this._onOpened(); this.dispatchEvent(new CustomEvent('imp-open-change', { detail: { open: true }, bubbles: true, composed: true })); }
      else this._onClosed(reason);
    }
    this._drv?.bumpEpoch();
  }

  private async _tryConfirm(trusted: boolean): Promise<void> {
    if (!this.open || this._pending || this._guarded || !this.matchSatisfied) return;
    if ((this._intent !== null || this.requireTrusted) && !trusted) return;
    if (this._errEl) { this._errEl.textContent = ''; this._errEl.hidden = true; }
    const fn = this.onConfirm;
    if (!fn) { this.dispatchEvent(new CustomEvent('imp-confirm', { bubbles: true, composed: true })); this._setOpen(false, 'confirm'); return; }
    const run = ++this._runId; this._pending = true; this._syncControls(); this._drv?.bumpEpoch();
    try {
      const res = await fn();
      if (run !== this._runId || !this._ac) return;
      this._pending = false;
      if (res === false) { this._syncControls(); this._drv?.bumpEpoch(); return; }
      this.dispatchEvent(new CustomEvent('imp-confirm', { bubbles: true, composed: true })); this._setOpen(false, 'confirm');
    } catch (err) {
      if (run !== this._runId || !this._ac) return;
      this._pending = false;
      if (this._errEl) { this._errEl.textContent = escapeApprovalText(err instanceof Error ? err.message : String(err)); this._errEl.hidden = false; }
      this._syncControls(); this._drv?.bumpEpoch();
    }
  }

  private _sync(): void {
    if (!this._panel || !this._doorBadge || !this._provBadge || !this._dl || !this._matchWrap || !this._matchLbl) return;
    const [inline, tone, intent, req, doc] = [this.variant === 'inline', this.tone, this._intent, this.requireMatch, this.ownerDocument];
    const title = escapeApprovalText(this.title), desc = escapeApprovalText(this.description);
    this.dataset['tone'] = tone; this.dataset['variant'] = this.variant;
    if (inline) {
      if (this._dlg) { this._scopeAc?.abort(); this._scopeAc = null; this._opener = null; this._dlg.open = false; this._dlg.hidden = true; this._dlg.remove(); }
      if (this._panel.parentNode !== this) this.appendChild(this._panel);
    } else {
      const dlg = this._ensureDlg(); dlg.hidden = false;
      if (!dlg.contains(this._panel)) dlg.appendChild(this._panel);
      if (dlg.parentNode !== this) this.appendChild(dlg);
      dlg.title = title; dlg.description = desc;
      if (this.open && !dlg.open && this._ac) this._openModalDlg(dlg);
    }
    this._panel.hidden = inline && !this.open;
    this._inlineTitle!.textContent = title; this._inlineDesc!.textContent = desc;
    this._inlineDesc!.hidden = !inline || !this.description;
    this._doorBadge.tone = tone; this._doorBadge.textContent = this.reversibility === 'one-way' ? 'One-way · cannot undo' : this.reversibility;
    if (intent) {
      this._provBadge.hidden = false; this._provBadge.textContent = escapeApprovalText(`${intent.caller.actorLabel} (${intent.caller.source})`);
      const pairs: [string, string][] = [['Command', intent.commandId]];
      if (intent.target) pairs.push(['Target', intent.target]);
      for (const d of intent.details ?? []) pairs.push([d.key, d.value]);
      if (intent.capabilities.length) pairs.push(['Capabilities', intent.capabilities.join(', ')]);
      this._dl.replaceChildren(...pairs.flatMap(([k, v]) => [Object.assign(doc.createElement('dt'), { textContent: escapeApprovalText(k) }), Object.assign(doc.createElement('dd'), { textContent: escapeApprovalText(v) })]));
      this._dl.hidden = false;
    } else { this._provBadge.hidden = true; this._dl.replaceChildren(); this._dl.hidden = true; }
    this._matchWrap.hidden = !req; if (req) this._matchLbl.textContent = `Type "${escapeApprovalText(req)}" to confirm`;
    this._syncControls();
  }
  private _syncControls(): void {
    if (!this._confirmBtn || !this._cancelBtn || !this._input) return;
    this.toggleAttribute('data-pending', this._pending); this.toggleAttribute('data-guarded', this._guarded);
    if (this._dlg) { this._dlg.loading = this._pending; this._dlg.dismissible = !this._pending; }
    this._cancelBtn.textContent = escapeApprovalText(this.cancelLabel); this._cancelBtn.disabled = this._pending;
    this._confirmBtn.textContent = escapeApprovalText(this.confirmLabel);
    this._confirmBtn.disabled = this._pending || this._guarded || !this.matchSatisfied;
    if (this._pending) this._confirmBtn.setAttribute('aria-busy', 'true'); else this._confirmBtn.removeAttribute('aria-busy');
    this._input.disabled = this._pending;
  }
}

export function defineConfirmGate(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-confirm-gate')) customElements.define('imp-confirm-gate', ImpConfirmGate);
}
defineConfirmGate();

export function confirmGate(opts: ConfirmGateOptions): Promise<boolean> {
  if (typeof document === 'undefined' || !document.body || opts.signal?.aborted) return Promise.resolve(false);
  const host = opts.host ?? document.body, el = host.ownerDocument.createElement('imp-confirm-gate') as ImpConfirmGate;
  const rec = el as unknown as Record<string, unknown>;
  for (const k of ['title', 'description', 'confirmLabel', 'cancelLabel', 'tone', 'requireMatch', 'reversibility', 'variant', 'guardMs', 'requireTrusted', 'intent', 'onConfirm', 'onCancel'] as const) {
    if (opts[k] !== undefined) rec[k] = opts[k];
  }
  const decision = el.waitForDecision(), onAbort = (): void => { if (el.isConnected) el.remove(); };
  opts.signal?.addEventListener('abort', onAbort, { once: true });
  host.appendChild(el); el.open = true;
  return decision.finally(() => { opts.signal?.removeEventListener('abort', onAbort); if (el.isConnected) el.remove(); });
}

export function installConfirmGate(opts?: { readonly seal?: ConfirmSeal; readonly host?: HTMLElement; readonly guardMs?: number }): void {
  const handler = (intent: ConfirmIntent, signal: AbortSignal): Promise<boolean> => confirmGate({
    title: intent.title, description: intent.summary, intent, signal, requireTrusted: true,
    guardMs: opts?.guardMs ?? CONFIRM_GUARD_MS, ...(opts?.host !== undefined ? { host: opts.host } : {}),
  });
  if (opts?.seal) opts.seal.seal(handler); else sealConfirmHandler(handler);
}
