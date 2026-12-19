// <imp-kbd> — Platform-aware Mac (⌘⇧⌥⌃) vs Linux/Win (Ctrl+Alt+Shift) keycap sequence (ui/SPEC.md §7.3 #28).
import { type KeyPlatform, detectPlatform, formatChord } from '../core/key';

export type { KeyPlatform };

export function formatKbdSequence(chord: string, platform: KeyPlatform = detectPlatform()): readonly string[] {
  const trimmed = chord.trim();
  if (!trimmed) return [];
  return formatChord(trimmed, platform).split(' ').filter(Boolean);
}

export class ImpKbd extends HTMLElement {
  static readonly observedAttributes = ['chord', 'platform'] as const;

  get chord(): string { return this.getAttribute('chord') ?? ''; }
  set chord(v: string) { if (v) this.setAttribute('chord', v); else this.removeAttribute('chord'); }
  get platform(): KeyPlatform | undefined { const p = this.getAttribute('platform'); return p === 'mac' || p === 'other' ? p : undefined; }
  set platform(v: KeyPlatform | undefined) { if (v === 'mac' || v === 'other') this.setAttribute('platform', v); else this.removeAttribute('platform'); }

  connectedCallback(): void {
    for (const k of ['chord', 'platform'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const r = this as unknown as Record<string, unknown>, v = r[k]; delete r[k]; r[k] = v; }
    }
    this._sync();
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void { /* pure DOM leaf */ }
  attributeChangedCallback(_n: string, o: string | null, v: string | null): void { if (o !== v && this.isConnected) this._sync(); }

  private _sync(): void {
    const plat = this.platform ?? detectPlatform(), strokes = formatKbdSequence(this.chord, plat), doc = this.ownerDocument;
    const nodes: Node[] = [];
    strokes.forEach((s, i) => {
      if (i > 0) nodes.push(doc.createTextNode(' '));
      nodes.push(Object.assign(doc.createElement('kbd'), { className: 'imp-kbd-cap', textContent: s }));
    });
    this.dataset['platform'] = plat; this.toggleAttribute('data-empty', !strokes.length); this.replaceChildren(...nodes);
  }
}

export function defineKbd(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-kbd')) customElements.define('imp-kbd', ImpKbd);
}
defineKbd();
