let impFieldSeq = 0;

/** Accessible labeled form field custom element (`<imp-field>`). */
export class ImpField extends HTMLElement {
  private _built = false;
  private _cfg: FieldConfig = { label: '' };
  private _controlEl: HTMLElement | null = null;
  private _errEl: HTMLDivElement | null = null;
  private _hintId = '';
  private _errId = '';

  connectedCallback(): void {
    if (!this._built) this.render();
  }

  set config(cfg: FieldConfig) {
    this._cfg = cfg || { label: '' };
    this.render();
  }

  get config(): FieldConfig {
    return this._cfg;
  }

  get controlEl(): HTMLElement | null {
    return this._controlEl;
  }

  get value(): string {
    const el = this._controlEl;
    if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement || el instanceof HTMLSelectElement) {
      return el.value;
    }
    return '';
  }

  set value(v: string) {
    const el = this._controlEl;
    if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement || el instanceof HTMLSelectElement) {
      el.value = String(v ?? '');
    }
  }

  get checked(): boolean {
    const el = this._controlEl;
    return el instanceof HTMLInputElement ? Boolean(el.checked) : false;
  }

  set checked(v: boolean) {
    const el = this._controlEl;
    if (el instanceof HTMLInputElement) el.checked = Boolean(v);
  }

  get error(): string {
    return this._cfg.error || '';
  }

  setError(message: string): void {
    this._cfg.error = message || '';
    if (!this._built) {
      this.render();
      return;
    }
    this._syncErrorDom();
  }

  private _syncDescribedBy(): void {
    const ctrl = this._controlEl;
    if (!ctrl) return;
    const ids: string[] = [];
    if (this._hintId) ids.push(this._hintId);
    if (this._cfg.error && this._errId) ids.push(this._errId);
    if (ids.length) ctrl.setAttribute('aria-describedby', ids.join(' '));
    else ctrl.removeAttribute('aria-describedby');
    if (this._cfg.error) ctrl.setAttribute('aria-invalid', 'true');
    else ctrl.removeAttribute('aria-invalid');
  }

  private _syncErrorDom(): void {
    const msg = (this._cfg.error || '').trim();
    this.classList.toggle('has-error', Boolean(msg));
    if (this._errEl) {
      this._errEl.textContent = msg;
      this._errEl.hidden = !msg;
    }
    this._syncDescribedBy();
  }

  private _buildControl(fieldId: string): HTMLElement {
    const cfg = this._cfg;
    if (cfg.control instanceof HTMLElement) {
      if (!cfg.control.id) cfg.control.id = fieldId;
      if (cfg.disabled && 'disabled' in cfg.control) {
        (cfg.control as HTMLInputElement).disabled = true;
      }
      return cfg.control;
    }
    const kind = cfg.type || 'text';
    if (kind === 'textarea') {
      const ta = document.createElement('textarea');
      ta.className = 'imp-field-control imp-field-textarea';
      ta.id = fieldId;
      if (cfg.name) ta.name = cfg.name;
      if (cfg.placeholder) ta.placeholder = cfg.placeholder;
      if (cfg.rows) ta.rows = cfg.rows;
      if (cfg.value != null) ta.value = cfg.value;
      if (cfg.required) {
        ta.required = true;
        ta.setAttribute('aria-required', 'true');
      }
      if (cfg.disabled) ta.disabled = true;
      if (cfg.onInput) ta.addEventListener('input', (e) => cfg.onInput!(ta.value, e));
      if (cfg.onChange) ta.addEventListener('change', (e) => cfg.onChange!(ta.value, e));
      return ta;
    }
    if (kind === 'select') {
      const sel = document.createElement('select');
      sel.className = 'imp-field-control imp-field-select';
      sel.id = fieldId;
      if (cfg.name) sel.name = cfg.name;
      for (const opt of cfg.options || []) {
        const o = document.createElement('option');
        o.value = opt.value;
        o.textContent = opt.label;
        if (opt.disabled) o.disabled = true;
        sel.appendChild(o);
      }
      if (cfg.value != null) sel.value = cfg.value;
      if (cfg.required) {
        sel.required = true;
        sel.setAttribute('aria-required', 'true');
      }
      if (cfg.disabled) sel.disabled = true;
      if (cfg.onChange) sel.addEventListener('change', (e) => cfg.onChange!(sel.value, e));
      return sel;
    }
    const inp = document.createElement('input');
    inp.type = kind;
    inp.className = kind === 'checkbox' ? 'imp-field-checkbox' : 'imp-field-control imp-field-input';
    inp.id = fieldId;
    if (cfg.name) inp.name = cfg.name;
    if (kind === 'checkbox') {
      inp.checked = Boolean(cfg.checked);
    } else {
      if (cfg.placeholder) inp.placeholder = cfg.placeholder;
      if (cfg.value != null) inp.value = cfg.value;
    }
    if (cfg.required) {
      inp.required = true;
      inp.setAttribute('aria-required', 'true');
    }
    if (cfg.disabled) inp.disabled = true;
    if (cfg.onInput) inp.addEventListener('input', (e) => cfg.onInput!(inp.value, e));
    if (cfg.onChange) {
      inp.addEventListener('change', (e) => cfg.onChange!(kind === 'checkbox' ? String(inp.checked) : inp.value, e));
    }
    return inp;
  }

  render(): void {
    this._built = true;
    const cfg = this._cfg || { label: '' };
    const seq = ++impFieldSeq;
    const fieldId = cfg.id || `imp-field-${seq}`;
    this._hintId = cfg.hint ? `${fieldId}-hint` : '';
    this._errId = `${fieldId}-err`;

    this.innerHTML = '';
    const isCheckbox = cfg.type === 'checkbox';
    this.classList.add('imp-field');
    this.classList.toggle('is-checkbox', isCheckbox);
    this.classList.toggle('has-error', Boolean(cfg.error));

    const labelEl = document.createElement('label');
    labelEl.className = 'imp-field-label';
    labelEl.htmlFor = fieldId;
    labelEl.textContent = cfg.label || '';
    if (cfg.required) {
      const req = document.createElement('span');
      req.className = 'imp-field-req';
      req.setAttribute('aria-hidden', 'true');
      req.textContent = ' *';
      labelEl.appendChild(req);
    }

    const ctrl = this._buildControl(fieldId);
    this._controlEl = ctrl;

    if (isCheckbox) {
      const row = document.createElement('div');
      row.className = 'imp-field-check-row';
      row.append(ctrl, labelEl);
      this.appendChild(row);
    } else {
      this.append(labelEl, ctrl);
    }

    if (cfg.hint) {
      const hintEl = document.createElement('div');
      hintEl.className = 'imp-field-hint';
      hintEl.id = this._hintId;
      hintEl.textContent = cfg.hint;
      this.appendChild(hintEl);
    }

    const errEl = document.createElement('div');
    errEl.className = 'imp-field-err';
    errEl.id = this._errId;
    errEl.setAttribute('role', 'alert');
    errEl.hidden = !cfg.error;
    errEl.textContent = cfg.error || '';
    this._errEl = errEl;
    this.appendChild(errEl);

    this._syncDescribedBy();
  }
}

/**
 * Create an accessible form field with `<label for>`, `aria-describedby`, and validation state.
 * @param {!Object} cfg Field configuration.
 * @return {!ImpField} Field custom element.
 */
export function createField(cfg: FieldConfig): ImpField {
  const el = document.createElement('imp-field') as ImpField;
  el.config = cfg;
  return el;
}