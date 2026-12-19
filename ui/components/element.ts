// Featherweight Light-DOM custom element base, reactive prop<->attr sync, 0-reparent slots & drivable hook (ui/SPEC.md §§1.2, 7.1).

import { type DrivableHandle, type DrivableSpec, type JsonObject, attachDrivable } from '../core/drivable';
import { type EffectScope, type Signal, createScope, effect as coreEffect, signal } from '../core/reactive';

export type SlotName = 'leading' | 'default' | 'trailing' | 'header' | 'actions' | 'footer' | 'empty';
export const SLOT_NAMES: readonly SlotName[] = Object.freeze(['leading', 'default', 'trailing', 'header', 'actions', 'footer', 'empty']);

export interface StringPropSpec<T extends string = string> {
  readonly kind: 'string'; readonly default: T; readonly values?: readonly T[]; readonly reflect?: boolean;
}
export interface BooleanPropSpec { readonly kind: 'boolean'; readonly default?: boolean; readonly reflect?: boolean; }
export interface NumberPropSpec { readonly kind: 'number'; readonly default: number; readonly reflect?: boolean; }
export type PropSpec = StringPropSpec | BooleanPropSpec | NumberPropSpec;
export type PropValue = string | boolean | number;

interface WiredProp { readonly prop: string; readonly attr: string; readonly spec: PropSpec; }
interface WiredCtor {
  readonly props?: Readonly<Record<string, PropSpec>>; observedAttributes?: readonly string[];
  __impProps?: ReadonlyMap<string, WiredProp>; __impByAttr?: ReadonlyMap<string, WiredProp>;
}

const SVG_NS = 'http://www.w3.org/2000/svg';
const BaseElement = (typeof HTMLElement !== 'undefined' ? HTMLElement : class {}) as typeof HTMLElement;
export const propToAttr = (prop: string): string => prop.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`);
export const attrToProp = (attr: string): string => attr.replace(/-([a-z])/g, (_, c: string) => c.toUpperCase());

function parseAttr(spec: PropSpec, raw: string | null): PropValue {
  if (spec.kind === 'boolean') return raw !== null;
  if (spec.kind === 'number') { const n = raw === null || !raw.trim() ? NaN : Number(raw); return Number.isFinite(n) ? n : spec.default; }
  return raw === null || (spec.values && !spec.values.includes(raw)) ? spec.default : raw;
}
function coerceProp(spec: PropSpec, v: unknown): PropValue {
  if (spec.kind === 'boolean') return Boolean(v);
  if (spec.kind === 'number') { const n = Number(v); return Number.isFinite(n) ? n : spec.default; }
  const s = v == null ? '' : String(v);
  return spec.values && !spec.values.includes(s) ? spec.default : s;
}

export function emitEvent<T>(target: EventTarget, type: string, detail: T, opts?: { readonly cancelable?: boolean }): CustomEvent<T> {
  const ev = new CustomEvent<T>(type, { detail, bubbles: true, composed: true, cancelable: Boolean(opts?.cancelable) });
  target.dispatchEvent(ev); return ev;
}
export function slotChildren(host: Element, slot: SlotName = 'default'): Element[] {
  return [...host.children].filter((ch) => !ch.hasAttribute('data-part') && (slot === 'default' ? !ch.getAttribute('data-slot') || ch.getAttribute('data-slot') === 'default' : ch.getAttribute('data-slot') === slot));
}
export function moveChild(parent: Element, node: Node, before: Node | null = null): void {
  if (node.parentNode === parent && node.nextSibling === before) return;
  const mb = (parent as Element & { moveBefore?: (n: Node, ref: Node | null) => void }).moveBefore;
  if (typeof mb === 'function' && node.parentNode === parent && parent.isConnected) mb.call(parent, node, before);
  else parent.insertBefore(node, before);
}
export function svgEl<K extends keyof SVGElementTagNameMap>(doc: Document, tag: K, attrs?: Readonly<Record<string, string>>): SVGElementTagNameMap[K] {
  const el = doc.createElementNS(SVG_NS, tag);
  if (tag === 'svg') { el.setAttribute('aria-hidden', 'true'); el.setAttribute('focusable', 'false'); el.setAttribute('data-imp-icon', ''); }
  if (attrs) for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
  return el;
}
export function syncControlName(host: Element, ctl: HTMLInputElement | HTMLButtonElement): void {
  const by = host.getAttribute('aria-labelledby'), direct = host.getAttribute('aria-label');
  if (by !== null) ctl.setAttribute('aria-labelledby', by); else if (!host.closest('imp-field')) ctl.removeAttribute('aria-labelledby');
  if (direct !== null) { ctl.removeAttribute('data-auto-label'); ctl.setAttribute('aria-label', direct); return; }
  const fb = !by && !ctl.labels?.length && !host.closest('imp-field')?.getAttribute('label')?.trim() ? (host.textContent ?? '').replace(/\s+/g, ' ').trim() : '';
  if (fb) { ctl.setAttribute('aria-label', fb); ctl.setAttribute('data-auto-label', ''); }
  else { ctl.removeAttribute('data-auto-label'); ctl.removeAttribute('aria-label'); }
}
export function controlLabel(host: Element, ctl: HTMLElement | null, fallback: string, useText = false): string {
  const direct = host.getAttribute('aria-label')?.trim() || ctl?.getAttribute('aria-label')?.trim();
  if (direct) return direct;
  const lbl = ctl?.id ? host.ownerDocument.querySelector(`label[for="${CSS.escape(ctl.id)}"]`)?.textContent?.replace(/\*\s*$/, '').trim() : '';
  return lbl || (useText ? (host.textContent ?? '').replace(/\s+/g, ' ').trim() : '') || fallback;
}

export abstract class ImpElement extends BaseElement {
  static readonly props?: Readonly<Record<string, PropSpec>>;
  readonly #sigs = new Map<string, Signal<PropValue>>();
  #ac: AbortController | null = null; #scope: EffectScope | null = null;
  #drv: DrivableHandle | null = null; #reflecting: string | null = null;
  get connectSignal(): AbortSignal | null { return this.#ac?.signal ?? null; }
  get drivableRef(): string | null { return this.#drv?.ref ?? null; }
  #sig(w: WiredProp): Signal<PropValue> {
    let s = this.#sigs.get(w.prop);
    if (!s) { s = signal<PropValue>(this.hasAttribute(w.attr) ? parseAttr(w.spec, this.getAttribute(w.attr)) : (w.spec.default ?? false)); this.#sigs.set(w.prop, s); }
    return s;
  }
  /** @internal */ _readProp(w: WiredProp): PropValue { return this.#sig(w).value; }
  /** @internal */ _writeProp(w: WiredProp, raw: unknown): void {
    const next = coerceProp(w.spec, raw), s = this.#sig(w), changed = !Object.is(s.peek(), next);
    if (w.spec.reflect !== false && this.#reflecting !== w.attr) {
      this.#reflecting = w.attr;
      try {
        if (w.spec.kind === 'boolean') this.toggleAttribute(w.attr, Boolean(next));
        else if (next === '' && w.spec.default === '') this.removeAttribute(w.attr);
        else if (this.getAttribute(w.attr) !== String(next)) this.setAttribute(w.attr, String(next));
      } finally { this.#reflecting = null; }
    }
    s.value = next;
    if (changed) this.bumpEpoch();
  }
  attributeChangedCallback(attr: string, oldVal: string | null, newVal: string | null): void {
    if (oldVal === newVal || this.#reflecting === attr) return;
    const w = (this.constructor as WiredCtor).__impByAttr?.get(attr);
    if (!w) return;
    const next = parseAttr(w.spec, newVal), s = this.#sig(w);
    if (!Object.is(s.peek(), next)) { s.value = next; this.bumpEpoch(); }
  }
  connectedCallback(): void {
    if (this.#ac && !this.#ac.signal.aborted) return;
    const bag = this as unknown as Record<string, unknown>;
    for (const w of (this.constructor as WiredCtor).__impProps?.values() ?? []) {
      if (Object.prototype.hasOwnProperty.call(this, w.prop)) { const v = bag[w.prop]; delete bag[w.prop]; this._writeProp(w, v); }
    }
    const ac = new AbortController();
    this.#ac = ac; this.#scope = createScope({ signal: ac.signal });
    this.setup(ac.signal);
    const spec = this.drivable();
    if (spec && !ac.signal.aborted) this.#drv = attachDrivable(this, spec, { signal: ac.signal });
  }
  disconnectedCallback(): void {
    if (this.isConnected || !this.#ac) return;
    const ac = this.#ac;
    this.#ac = null; this.#scope = null; this.#drv = null;
    ac.abort(); this.teardown();
  }
  protected setup(_signal: AbortSignal): void {}
  protected teardown(): void {}
  protected drivable(): DrivableSpec<JsonObject> | null { return null; }
  protected bumpEpoch(): void { this.#drv?.bumpEpoch(); }
  protected effect(fn: () => void | (() => void)): () => void {
    const run = (): () => void => coreEffect(fn, this.#ac ? { signal: this.#ac.signal } : undefined);
    return this.#scope ? this.#scope.run(run) : run();
  }
  protected emit<T>(type: string, detail: T, opts?: { readonly cancelable?: boolean }): CustomEvent<T> { return emitEvent(this, type, detail, opts); }
}

export function defineComponent<T extends CustomElementConstructor>(tag: `imp-${string}`, ctor: T): T {
  const c = ctor as unknown as WiredCtor;
  if (!Object.prototype.hasOwnProperty.call(c, '__impProps')) {
    const byProp = new Map<string, WiredProp>(), byAttr = new Map<string, WiredProp>();
    for (const [prop, spec] of Object.entries(c.props ?? {})) {
      const w: WiredProp = { prop, attr: propToAttr(prop), spec };
      byProp.set(prop, w); byAttr.set(w.attr, w);
      if (!Object.getOwnPropertyDescriptor(ctor.prototype, prop)) {
        Object.defineProperty(ctor.prototype, prop, {
          configurable: true, enumerable: true,
          get(this: ImpElement) { return this._readProp(w); },
          set(this: ImpElement, v: unknown) { this._writeProp(w, v); },
        });
      }
    }
    const extra = Object.prototype.hasOwnProperty.call(c, 'observedAttributes') ? (c.observedAttributes ?? []) : [];
    c.__impProps = byProp; c.__impByAttr = byAttr;
    c.observedAttributes = Object.freeze([...new Set([...byAttr.keys(), ...extra])]);
  }
  const reg = globalThis.customElements;
  if (reg && !reg.get(tag)) reg.define(tag, ctor);
  return ctor;
}
