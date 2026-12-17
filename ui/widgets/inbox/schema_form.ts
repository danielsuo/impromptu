/**
 * Schema-driven form renderer for `input_request` Inbox prompts (`CL-7B`).
 * Builds accessible choice pills (`enum`/`boolean`), numeric inputs, structured
 * `object` multi-field forms, or a focused free-text `<textarea>` with zero raw HTML.
 */

import {createChip, createField} from '@imp/components';

/** Result of reading the current user input from a rendered prompt form. */
export interface SchemaFormReadout {
  readonly ok: boolean;
  readonly value?: unknown;
  readonly text?: string;
  readonly error?: string;
}

/** Mounted prompt form handle returning its DOM root and value reader. */
export interface SchemaFormHandle {
  readonly element: HTMLElement;
  readonly read: () => SchemaFormReadout;
}

function buildChoiceButtons(
  options: readonly unknown[],
  onQuickSubmit?: (val: unknown) => void,
): SchemaFormHandle {
  const wrap = document.createElement('div');
  wrap.className = 'w-inbox-choices';
  wrap.dataset.inboxChoices = '1';
  let selectedIdx = -1;
  const btns: HTMLButtonElement[] = [];

  options.forEach((opt, idx) => {
    const label = typeof opt === 'boolean' ? (opt ? 'Yes' : 'No') : String(opt);
    const btn = createChip({
      label,
      pressed: false,
      onClick: () => {
        selectedIdx = idx;
        btns.forEach((b, j) => {
          const sel = j === idx;
          b.classList.toggle('is-selected', sel);
          b.classList.toggle('active', sel);
          b.setAttribute('aria-pressed', sel ? 'true' : 'false');
        });
        onQuickSubmit?.(opt);
      },
    });
    btn.classList.add('w-inbox-choice');
    btn.dataset.choiceValue = JSON.stringify(opt);
    btns.push(btn);
    wrap.appendChild(btn);
  });

  return {
    element: wrap,
    read: () => {
      if (selectedIdx < 0) {
        return {ok: false, error: 'Please select an option'};
      }
      return {ok: true, value: options[selectedIdx]};
    },
  };
}

function buildObjectForm(schema: Record<string, unknown>): SchemaFormHandle {
  const wrap = document.createElement('div');
  wrap.className = 'w-inbox-object-form';
  wrap.dataset.inboxObjectForm = '1';

  const props = (schema.properties || {}) as Record<
    string,
    Record<string, unknown>
  >;
  const required = new Set(
    Array.isArray(schema.required) ? schema.required.map((k) => String(k)) : [],
  );
  const readers: Array<{
    key: string;
    req: boolean;
    read: () => SchemaFormReadout;
  }> = [];

  for (const [key, prop] of Object.entries(props)) {
    const isReq = required.has(key);
    const labelText = String(prop.title || key);
    const hint =
      typeof prop.description === 'string' && prop.description.trim()
        ? prop.description
        : undefined;
    const propType = String(prop.type || 'string').toLowerCase();

    if (Array.isArray(prop.enum) && prop.enum.length > 0) {
      const field = createField({
        label: labelText,
        type: 'select',
        required: isReq,
        hint,
        options: prop.enum.map((opt) => ({
          value: JSON.stringify(opt),
          label: String(opt),
        })),
      });
      if (field.controlEl) field.controlEl.dataset.fieldKey = key;
      readers.push({
        key,
        req: isReq,
        read: () => ({ok: true, value: JSON.parse(field.value)}),
      });
      wrap.appendChild(field);
    } else if (propType === 'boolean') {
      const field = createField({
        label: labelText,
        type: 'checkbox',
        required: isReq,
        hint,
        checked: prop.default === true,
      });
      if (field.controlEl) field.controlEl.dataset.fieldKey = key;
      readers.push({
        key,
        req: isReq,
        read: () => ({ok: true, value: field.checked}),
      });
      wrap.appendChild(field);
    } else if (propType === 'number' || propType === 'integer') {
      const field = createField({
        label: labelText,
        type: 'number',
        required: isReq,
        hint,
        value: typeof prop.default === 'number' ? String(prop.default) : undefined,
      });
      const inp = field.controlEl as HTMLInputElement;
      inp.dataset.fieldKey = key;
      inp.step = propType === 'integer' ? '1' : 'any';
      if (typeof prop.minimum === 'number') inp.min = String(prop.minimum);
      if (typeof prop.maximum === 'number') inp.max = String(prop.maximum);
      readers.push({
        key,
        req: isReq,
        read: () => {
          const raw = inp.value.trim();
          if (!raw) {
            return isReq
              ? {ok: false, error: `${key} is required`}
              : {ok: true, value: undefined};
          }
          const num = Number(raw);
          if (!Number.isFinite(num)) {
            return {ok: false, error: `${key} must be a valid number`};
          }
          if (propType === 'integer' && !Number.isInteger(num)) {
            return {ok: false, error: `${key} must be an integer`};
          }
          return {ok: true, value: num};
        },
      });
      wrap.appendChild(field);
    } else {
      const field = createField({
        label: labelText,
        type: 'text',
        required: isReq,
        hint,
        value: typeof prop.default === 'string' ? prop.default : undefined,
      });
      if (field.controlEl) field.controlEl.dataset.fieldKey = key;
      readers.push({
        key,
        req: isReq,
        read: () => {
          const raw = field.value;
          if (isReq && !raw.trim()) {
            return {ok: false, error: `${key} is required`};
          }
          if (!isReq && !raw) return {ok: true, value: undefined};
          return {ok: true, value: raw};
        },
      });
      wrap.appendChild(field);
    }
  }

  return {
    element: wrap,
    read: () => {
      const out: Record<string, unknown> = {};
      for (const r of readers) {
        const res = r.read();
        if (!res.ok) return res;
        if (res.value !== undefined) out[r.key] = res.value;
      }
      return {ok: true, value: out};
    },
  };
}

/** Creates a schema-driven or free-text form for an `input_request` prompt. */
export function buildPromptForm(
  schema: Record<string, unknown> | null | undefined,
  onQuickSubmit?: (val?: unknown) => void,
): SchemaFormHandle {
  if (schema && Array.isArray(schema.enum) && schema.enum.length > 0) {
    return buildChoiceButtons(schema.enum);
  }

  const ty = typeof schema?.type === 'string' ? schema.type.toLowerCase() : '';
  if (ty === 'boolean') {
    return buildChoiceButtons([true, false]);
  }
  if (ty === 'number' || ty === 'integer') {
    const field = createField({
      label: 'Response',
      type: 'number',
      placeholder: ty === 'integer' ? 'Enter an integer…' : 'Enter a number…',
    });
    field.classList.add('w-inbox-sr-label');
    const inp = field.controlEl as HTMLInputElement;
    inp.step = ty === 'integer' ? '1' : 'any';
    if (typeof schema?.minimum === 'number') inp.min = String(schema.minimum);
    if (typeof schema?.maximum === 'number') inp.max = String(schema.maximum);
    inp.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
        e.preventDefault();
        onQuickSubmit?.();
      }
    });
    return {
      element: field,
      read: () => {
        const raw = inp.value.trim();
        if (!raw) return {ok: false, error: 'Please enter a number'};
        const n = Number(raw);
        if (!Number.isFinite(n)) return {ok: false, error: 'Invalid number'};
        if (ty === 'integer' && !Number.isInteger(n)) {
          return {ok: false, error: 'Must be an integer'};
        }
        return {ok: true, value: n};
      },
    };
  }
  if (
    ty === 'object' &&
    schema?.properties &&
    typeof schema.properties === 'object'
  ) {
    return buildObjectForm(schema);
  }

  const textField = createField({
    label: 'Response',
    type: 'textarea',
    rows: 3,
    placeholder: 'Type your response… (Cmd/Ctrl+Enter to submit)',
  });
  textField.classList.add('w-inbox-sr-label');
  const ta = textField.controlEl as HTMLTextAreaElement;
  ta.dataset.inboxTextInput = '1';
  ta.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
      e.preventDefault();
      onQuickSubmit?.();
    }
  });
  return {
    element: textField,
    read: () => {
      const raw = ta.value;
      if (!raw.trim()) return {ok: false, error: 'Please enter a response'};
      return {ok: true, text: raw, value: raw};
    },
  };
}
