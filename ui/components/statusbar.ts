// <imp-statusbar> — compact priority-slotted passive status strip with polite aria-live (ui/SPEC.md §7.2.5, §7.3 #79).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { attachPress } from '../core/press';

export type StatusTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger' | 'info';
export type StatusSlot = 'start' | 'center' | 'end';
export interface StatusItem {
  readonly id: string; readonly label?: string; readonly ariaLabel?: string;
  readonly icon?: string | (() => Node); readonly slot?: StatusSlot; readonly priority?: number;
  readonly tone?: StatusTone; readonly live?: boolean; readonly onAction?: () => void;
}

const TONES = new Set<string>(['neutral', 'accent', 'ok', 'warn', 'danger', 'info']);
const TONE_GLYPH: Readonly<Record<Exclude<StatusTone, 'neutral' | 'accent'>, string>> = { ok: '●', warn: '▲', danger: '◆', info: '•' };
interface Entry { readonly id: string; readonly el: HTMLElement; readonly priority: number; width: number; }

export class ImpStatusbar extends HTMLElement {
  static readonly observedAttributes = ['compact', 'label'];
  private _items: readonly StatusItem[] = [];
  private _entries: Entry[] = [];
  private _hiddenIds: string[] = [];
  private _slots: Record<StatusSlot, HTMLDivElement> | null = null;
  private _live: HTMLSpanElement | null = null;
  private _ac: AbortController | null = null;
  private _itemAc: AbortController | null = null;
  private _ro: ResizeObserver | null = null;
  private _drivable: DrivableHandle | null = null;
  private _lastLive = '';

  get items(): readonly StatusItem[] { return this._items; }
  set items(v: readonly StatusItem[]) { this._items = v ?? []; if (this.isConnected) this._render(); }
  get compact(): boolean { return this.hasAttribute('compact') && this.getAttribute('compact') !== 'false'; }
  set compact(v: boolean) { this.toggleAttribute('compact', v); }
  get label(): string { return this.getAttribute('label') ?? this.getAttribute('aria-label') ?? 'Status'; }
  set label(v: string) { if (v) this.setAttribute('label', v); else this.removeAttribute('label'); }
  get hiddenIds(): readonly string[] { return this._hiddenIds; }

  connectedCallback(): void {
    for (const k of ['items', 'compact', 'label'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const s = this as unknown as Record<string, unknown>, v = s[k]; delete s[k]; s[k] = v; }
    }
    if (!this._slots) {
      const mk = (slot: StatusSlot): HTMLDivElement => { const d = document.createElement('div'); d.dataset['part'] = slot; return d; };
      const live = document.createElement('span');
      live.dataset['part'] = 'live'; live.setAttribute('aria-live', 'polite'); live.setAttribute('aria-atomic', 'true');
      this._slots = { start: mk('start'), center: mk('center'), end: mk('end') }; this._live = live;
      this.append(this._slots.start, this._slots.center, this._slots.end, live);
    }
    if (!this.hasAttribute('role')) this.setAttribute('role', 'region');
    this.setAttribute('aria-label', this.label);
    this._ac?.abort();
    const ac = (this._ac = new AbortController());
    this._render();
    if (typeof ResizeObserver === 'function') { this._ro = new ResizeObserver(() => this._shed()); this._ro.observe(this); }
    this._drivable = attachDrivable(this, {
      kind: 'statusbar', label: () => this.label,
      state: () => ({ itemCount: this._entries.length, hiddenIds: [...this._hiddenIds], compact: this.compact }),
    }, { signal: ac.signal });
  }
  disconnectedCallback(): void {
    this._ro?.disconnect(); this._ro = null; this._itemAc?.abort(); this._itemAc = null; this._ac?.abort(); this._ac = null; this._drivable = null;
  }
  attributeChangedCallback(name: string, prev: string | null, next: string | null): void {
    if (prev !== next && this.isConnected) { if (name === 'label') this.setAttribute('aria-label', this.label); this._shed(); }
  }

  private _render(): void {
    if (!this._slots) return;
    this._itemAc?.abort();
    const iac = (this._itemAc = new AbortController());
    for (const s of ['start', 'center', 'end'] as const) this._slots[s].replaceChildren();
    const entries: Entry[] = [], liveParts: string[] = [];
    for (const item of this._items) {
      const slot: StatusSlot = item.slot === 'center' || item.slot === 'end' ? item.slot : 'start';
      const tone: StatusTone = item.tone && TONES.has(item.tone) ? item.tone : 'neutral';
      const text = item.label?.trim() ?? '', a11y = (item.ariaLabel ?? text).trim(), iconOnly = text === '';
      const el = item.onAction ? document.createElement('button') : document.createElement('span');
      if (el instanceof HTMLButtonElement) {
        el.type = 'button';
        attachPress(el, { signal: iac.signal, onPress: () => { item.onAction?.(); this.dispatchEvent(new CustomEvent('imp-action', { bubbles: true, composed: true, detail: { id: item.id } })); } });
      } else if (iconOnly && a11y) el.setAttribute('role', 'img');
      el.dataset['part'] = 'item'; el.dataset['itemId'] = item.id; el.dataset['tone'] = tone;
      el.toggleAttribute('data-icon-only', iconOnly);
      if (a11y && (iconOnly || item.ariaLabel)) el.setAttribute('aria-label', a11y);
      if (item.icon !== undefined || (tone !== 'neutral' && tone !== 'accent')) {
        const ic = document.createElement('span'); ic.dataset['part'] = 'icon'; ic.setAttribute('aria-hidden', 'true');
        if (typeof item.icon === 'function') ic.appendChild(item.icon());
        else ic.textContent = item.icon ?? TONE_GLYPH[tone as Exclude<StatusTone, 'neutral' | 'accent'>];
        el.appendChild(ic);
      }
      if (text) { const tx = document.createElement('span'); tx.dataset['part'] = 'text'; tx.textContent = text; el.appendChild(tx); }
      this._slots[slot].appendChild(el);
      entries.push({ id: item.id, el, priority: Number.isFinite(item.priority) ? Number(item.priority) : 0, width: 0 });
      if ((item.live ?? (tone === 'warn' || tone === 'danger')) && a11y) liveParts.push(a11y);
    }
    for (const ch of Array.from(this.children)) {
      if (ch instanceof HTMLElement && !ch.dataset['part']) {
        const p = Number(ch.dataset['priority'] ?? '0');
        entries.push({ id: ch.id || `slot-${entries.length}`, el: ch, priority: Number.isFinite(p) ? p : 0, width: 0 });
      }
    }
    this._entries = entries;
    const msg = liveParts.join(' · ');
    if (this._live && msg !== this._lastLive) { this._lastLive = msg; this._live.textContent = msg; }
    this._shed();
  }

  private _shed(): void {
    const entries = this._entries;
    for (const e of entries) e.el.hidden = false;
    const avail = this.clientWidth;
    if (avail <= 0 || !entries.length) { this._hiddenIds = []; return; }
    const cs = this.ownerDocument?.defaultView?.getComputedStyle?.(this);
    const pad = cs ? (Number.parseFloat(cs.paddingInlineStart) || 0) + (Number.parseFloat(cs.paddingInlineEnd) || 0) : 0;
    const rg = cs ? Number.parseFloat(cs.columnGap) : Number.NaN, gap = Number.isFinite(rg) ? rg : 4, budget = Math.max(0, avail - pad);
    this.setAttribute('data-measuring', '');
    try { for (const e of entries) { const w = Math.ceil(e.el.getBoundingClientRect().width); if (w > 0) e.width = w; } } finally { this.removeAttribute('data-measuring'); }
    const total = (): number => { const v = entries.filter((e) => !e.el.hidden); return v.reduce((s, e) => s + e.width, 0) + Math.max(0, v.length - 1) * gap; };
    const hidden: string[] = [];
    for (const { e } of entries.map((e, i) => ({ e, i })).filter(({ e }) => e.priority > 0).sort((a, b) => b.e.priority - a.e.priority || b.i - a.i)) {
      if (total() <= budget && this.scrollWidth <= avail + 1) break;
      e.el.hidden = true; hidden.push(e.id);
    }
    this._hiddenIds = hidden; this._drivable?.bumpEpoch();
  }
}

export function defineStatusbar(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-statusbar')) customElements.define('imp-statusbar', ImpStatusbar);
}
defineStatusbar();
