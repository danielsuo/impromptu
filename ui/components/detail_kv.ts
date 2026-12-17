/** Key-value detail list custom element (`<imp-kv>`). */
export class ImpDetailKV extends HTMLElement {
  private _built = false;
  private _items: DetailKVPair[] = [];

  connectedCallback(): void {
    if (!this._built) this.render();
  }

  set items(pairs: DetailKVPair[]) {
    this._items = Array.isArray(pairs) ? pairs : [];
    this.render();
  }

  render(): void {
    this._built = true;
    const pairs = this._items || [];
    this.innerHTML = '';
    this.classList.add('imp-kv');
    for (const pair of pairs) {
      if (!pair) continue;
      const [k, v] = Array.isArray(pair) ? pair : [pair.label, pair.value];
      if (v == null || v === '') continue;
      const row = document.createElement('div');
      row.className = 'imp-kv-row';
      const key = document.createElement('span');
      key.className = 'imp-kv-key';
      key.textContent = String(k);
      const val = document.createElement('span');
      val.className = 'imp-kv-val';
      if (v instanceof Node) {
        val.appendChild(v);
      } else {
        val.textContent = String(v);
      }
      row.append(key, val);
      this.appendChild(row);
    }
  }
}

/**
 * Create a key-value detail list element from label/value pairs.
 * @param {!Array<*>} pairs Key-value pairs to render.
 * @return {!HTMLElement} Detail key-value custom element.
 */
export function createDetailKV(pairs: DetailKVPair[]): ImpDetailKV {
  const el = document.createElement('imp-kv') as ImpDetailKV;
  el.items = pairs;
  return el;
}
