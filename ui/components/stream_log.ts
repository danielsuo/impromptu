/** Scrollable log stream custom element (`<imp-stream>`). */
export class ImpStreamLog extends HTMLElement {
  private _built = false;
  private _cfg: StreamLogConfig = {};

  connectedCallback(): void {
    if (!this._built) this.render();
  }

  set config(cfg: StreamLogConfig) {
    this._cfg = cfg || {};
    this.render();
  }

  render(): void {
    this._built = true;
    const cfg = this._cfg || {};
    this.innerHTML = '';
    this.className = cfg.mono ? 'imp-stream mono' : 'imp-stream';
    const entries = Array.isArray(cfg.entries) ? cfg.entries : [];
    if (!entries.length) {
      const empty = document.createElement('div');
      empty.className = 'imp-empty';
      empty.textContent = cfg.emptyText || 'No entries.';
      this.appendChild(empty);
      return;
    }
    for (const entry of entries) {
      if (typeof cfg.renderEntry === 'function') {
        const node = cfg.renderEntry(entry);
        if (node) this.appendChild(node);
      } else {
        const line = document.createElement('div');
        line.className = 'imp-stream-line';
        line.textContent = typeof entry === 'string' ? entry : JSON.stringify(entry);
        this.appendChild(line);
      }
    }
  }
}

/**
 * Create a scrollable log stream container element.
 * @param {!Object} cfg Stream log configuration.
 * @return {!HTMLElement} Stream log custom element.
 */
export function createStreamLog<T = unknown>(cfg: StreamLogConfig<T>): ImpStreamLog {
  const el = document.createElement('imp-stream') as ImpStreamLog;
  el.config = cfg as StreamLogConfig;
  return el;
}
