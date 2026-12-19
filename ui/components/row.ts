// Cohort-S Component #84: <imp-row> — dense list/popover/settings row w/ 0-reparent leading/trailing slots & press.ts (ui/SPEC.md §7.3 #84).
import { type DrivableHandle, type JsonObject, attachDrivable } from '../core/drivable';
import { type InputModality, type PressEvent, attachPress } from '../core/press';
import { ImpElement, type PropSpec, defineComponent } from './element';

export const IMP_ROW_TAG = 'imp-row' as const;
export interface RowActionDetail { readonly id: 'activate'; readonly itemKey?: string; readonly modality: InputModality; readonly shiftKey: boolean; readonly metaKey: boolean; readonly ctrlKey: boolean; readonly altKey: boolean; }
const SEL_ROLES = new Set(['option', 'row', 'tab', 'treeitem']);

export class ImpRow extends ImpElement {
  static override readonly props: Readonly<Record<string, PropSpec>> = Object.freeze({
    title: { kind: 'string', default: '', reflect: false }, subtitle: { kind: 'string', default: '' },
    selected: { kind: 'boolean' }, interactive: { kind: 'boolean' }, disabled: { kind: 'boolean' },
  });
  static readonly observedAttributes: readonly string[] = ['role', 'data-list-managed'];
  declare title: string; declare subtitle: string; declare selected: boolean; declare interactive: boolean; declare disabled: boolean;
  #body: HTMLDivElement | null = null; #titleEl: HTMLSpanElement | null = null; #subEl: HTMLSpanElement | null = null;
  #drvAc: AbortController | null = null; #drv: DrivableHandle | null = null; #ownRole = false; #ownTab = false; #syncing = false;

  #managed(): boolean { return this.hasAttribute('data-list-managed') || Boolean(this.closest('imp-list')); }
  protected override bumpEpoch(): void { super.bumpEpoch(); this.#drv?.bumpEpoch(); }
  override attributeChangedCallback(a: string, o: string | null, n: string | null): void {
    if (o === n) return;
    super.attributeChangedCallback(a, o, n);
    if (!this.#syncing && (a === 'role' || a === 'data-list-managed') && this.connectSignal) { if (a === 'role') this.#ownRole = false; this.#syncMeta(this.connectSignal); }
  }
  #activate(ev?: Partial<PressEvent>): boolean {
    if (!this.interactive || this.disabled) return false;
    const itemKey = this.dataset['key'] ?? (this.id || undefined);
    this.emit<RowActionDetail>('imp-action', { id: 'activate', ...(itemKey !== undefined ? { itemKey } : {}), modality: ev?.modality ?? 'virtual',
      shiftKey: Boolean(ev?.shiftKey), metaKey: Boolean(ev?.metaKey), ctrlKey: Boolean(ev?.ctrlKey), altKey: Boolean(ev?.altKey) });
    return true;
  }
  #syncMeta(signal: AbortSignal): void {
    const sel = this.selected, inter = this.interactive, dis = this.disabled, m = this.#managed();
    this.#syncing = true;
    try {
      if (inter && !m) {
        if (!this.hasAttribute('role')) { this.setAttribute('role', 'button'); this.#ownRole = true; }
        if (!this.hasAttribute('tabindex') || this.#ownTab) { this.setAttribute('tabindex', dis ? '-1' : '0'); this.#ownTab = true; }
      } else { if (this.#ownRole) { this.removeAttribute('role'); this.#ownRole = false; } if (this.#ownTab) { this.removeAttribute('tabindex'); this.#ownTab = false; } }
      const role = this.getAttribute('role');
      if (role && SEL_ROLES.has(role)) this.setAttribute('aria-selected', sel ? 'true' : 'false'); else this.removeAttribute('aria-selected');
      if (dis && (inter || role !== null)) this.setAttribute('aria-disabled', 'true'); else this.removeAttribute('aria-disabled');
    } finally { this.#syncing = false; }
    const want = inter && !m && !signal.aborted;
    if (want && this.#drvAc && !this.#drvAc.signal.aborted) return;
    if (!want) { this.#drvAc?.abort(); this.#drvAc = null; this.#drv = null; return; }
    const ac = (this.#drvAc = new AbortController());
    attachPress(this, { signal: ac.signal, disabled: () => this.disabled, onPress: (ev) => { this.#activate(ev); } });
    this.#drv = attachDrivable(this, {
      kind: 'imp-row', key: () => this.dataset['key'] ?? this.id, label: () => this.getAttribute('aria-label')?.trim() || this.title.trim() || 'Row',
      state: (): JsonObject => ({ title: this.title, subtitle: this.subtitle, selected: this.selected, interactive: this.interactive, disabled: this.disabled }),
      commands: [{ id: 'row.activate', title: 'Activate row', description: 'Activates this interactive row.', door: 'two-way', capabilities: ['ui.select'], run: () => this.#activate() }],
    }, { signal: ac.signal });
  }
  protected override setup(signal: AbortSignal): void {
    if (!this.#body) {
      const doc = this.ownerDocument, b = doc.createElement('div'), t = doc.createElement('span'), s = doc.createElement('span');
      b.dataset['part'] = 'body'; t.dataset['part'] = 'title'; s.dataset['part'] = 'subtitle'; b.append(t, s); this.#body = b; this.#titleEl = t; this.#subEl = s;
    }
    if (this.#body.parentElement !== this) this.appendChild(this.#body); // 0-reparent: leading/trailing ordered via CSS flex.
    this.effect(() => {
      const ttl = this.title, sub = this.subtitle, sel = this.selected; void this.interactive; void this.disabled;
      this.#titleEl!.textContent = ttl; this.#subEl!.textContent = sub; this.#subEl!.hidden = !sub.length;
      this.toggleAttribute('data-selected', sel); this.#syncMeta(signal);
    });
  }
  protected override teardown(): void { this.#drvAc?.abort(); this.#drvAc = null; this.#drv = null; }
}

export const defineRow = (): typeof ImpRow => defineComponent(IMP_ROW_TAG, ImpRow);
defineRow();

