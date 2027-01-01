// Inline Decision Card (What, Where, When) approval scope picker and calm v2
// action-row reconciler (`Allow` · `Deny` + `once ▾` -> `Allow & save`).

import '@imp/components/button.js';
import type { ButtonVariant, ImpButton } from '@imp/components/button.js';
import type {
  PermissionCardActionLike,
  PermissionCardActionsHost,
  PermissionCardPromptLike,
  PermissionScopeOption,
  PermissionScopePicker,
  PermissionScopePrompt,
  PermissionScopeSelection,
  PermissionWhatKey,
  PermissionWhenKey,
  PermissionWhereKey,
} from '@imp/components/decision_commit.js';
import { buildPermissionScopeOptions } from './policy.js';

export type {
  PermissionCardActionLike,
  PermissionCardActionsHost,
  PermissionCardPromptLike,
  PermissionScopePicker,
};

const RESUMING_LABEL = 'Resuming…';

const setText = (el: Node, text: string): void => {
  if (el.textContent !== text) el.textContent = text;
};

const mkEl = <T extends HTMLElement>(
  doc: Document,
  tag: string,
  cls: string,
  part?: string,
  role?: string,
): T => {
  const e = doc.createElement(tag) as T;
  e.className = cls;
  if (part) e.dataset['part'] = part;
  if (role) e.setAttribute('role', role);
  return e;
};

const mkBtn = (doc: Document, action: string, label: string, variant: ButtonVariant): ImpButton => {
  const b = doc.createElement('imp-button') as ImpButton;
  b.size = 'sm';
  b.variant = variant;
  b.dataset['action'] = action;
  b.textContent = label;
  return b;
};

const setBtnBusy = (b: ImpButton, dis: boolean, loading: boolean, label: string): void => {
  b.disabled = dis;
  b.loading = loading;
  setText(b, label);
};

/** Reconciles the calm v2 action row (`Allow` · `Deny` + `once ▾`) or standard decision buttons. */
export function syncPermissionCardActions<
  A extends PermissionCardActionLike,
  P extends PermissionCardPromptLike<A>,
>(
  doc: Document,
  sig: AbortSignal,
  c: PermissionCardActionsHost<A, P>,
  busyKey: string | null,
  resuming: boolean,
  onSubmit: (p: P, a: A, btn: ImpButton, scope?: PermissionScopeSelection) => void,
): void {
  const p = c.prompt;
  const hasPicker = p.kind === 'approval' && p.actions.some((a) => a.actionAttr === 'allow-once' && !a.confirm);
  const shown = hasPicker ? p.actions.filter((a) => a.actionAttr !== 'allow-session') : p.actions;
  const aSig = `${hasPicker ? 1 : 0}|${shown.map((a) => `${a.key}:${a.label}:${a.variant}:${a.actionAttr}`).join('|')}`;
  if (c.actionsSig !== aSig) {
    c.actionsSig = aSig;
    c.buttons.clear();
    const nodes: HTMLElement[] = shown.map((act) => {
      const btn = mkBtn(doc, act.actionAttr, act.label, act.variant);
      btn.dataset['optionId'] = act.optionId;
      if (act.title) btn.title = act.title;
      const key = act.key;
      btn.addEventListener('imp-action', () => {
        const cur = c.prompt.actions.find((x) => x.key === key);
        if (cur) {
          onSubmit(
            c.prompt,
            cur,
            btn,
            cur.actionAttr === 'allow-once' && c.picker.willSave() ? c.picker.selection() : undefined,
          );
        }
      }, { signal: sig });
      c.buttons.set(key, btn);
      return btn;
    });
    if (hasPicker) nodes.push(c.picker.toggle);
    c.actionsEl.replaceChildren(...nodes);
  }
  c.picker.setVisible(hasPicker);
  if (hasPicker) c.picker.sync(p, busyKey !== null);
  if (busyKey) c.root.dataset['pending'] = 'true';
  else delete c.root.dataset['pending'];
  for (const act of shown) {
    const btn = c.buttons.get(act.key);
    const idle = act.actionAttr === 'allow-once' && c.picker.willSave() ? 'Allow & save' : act.label;
    if (btn) {
      setBtnBusy(
        btn,
        busyKey !== null,
        busyKey === act.key,
        busyKey === act.key ? (resuming ? RESUMING_LABEL : act.pendingLabel) : idle,
      );
    }
  }
}

/** Creates the quiet `once ▾` toggle + 3 flat borderless `What / Where / When` inline rows. */
export function createPermissionScopePicker(
  doc: Document,
  signal: AbortSignal,
  onChange: () => void,
): PermissionScopePicker {
  const toggle = mkEl<HTMLButtonElement>(doc, 'button', 'stp-sc-tog', 'permission-scope-toggle');
  toggle.type = 'button';
  toggle.dataset['action'] = 'toggle-scope';
  toggle.setAttribute('aria-expanded', 'false');
  const panel = mkEl<HTMLDivElement>(doc, 'div', 'stp-sc', 'permission-scope-panel');
  panel.hidden = true;
  const rows = (['what', 'where', 'when'] as const).map((axis) => {
    const row = mkEl<HTMLDivElement>(doc, 'div', 'stp-sc-row', `permission-scope-${axis}`, 'group');
    const lbl = mkEl<HTMLSpanElement>(doc, 'span', 'stp-sc-lbl');
    lbl.textContent = axis === 'what' ? 'What' : (axis === 'where' ? 'Where' : 'When');
    row.setAttribute('aria-label', lbl.textContent);
    const seg = mkEl<HTMLDivElement>(doc, 'div', 'stp-sc-seg');
    row.append(lbl, seg);
    panel.appendChild(row);
    return { axis, seg };
  });

  let open = false;
  let disabled = false;
  let visible = true;
  let optsSig = '';
  let defs = buildPermissionScopeOptions({ tool: null, command: '', sessionId: null });
  const sel: { what: PermissionWhatKey; where: PermissionWhereKey; when: PermissionWhenKey } = {
    what: 'exact',
    where: 'everywhere',
    when: 'once',
  };
  let touchedWhere = false;

  const lblOf = <K extends string>(list: readonly PermissionScopeOption<K>[], k: K): string =>
    list.find((o) => o.key === k)?.label ?? list[0]!.label;

  const paint = (): void => {
    const isOnce = sel.when === 'once';
    const tag = isOnce
      ? 'once'
      : `${lblOf(defs.what, sel.what)} · ${lblOf(defs.where, sel.where)} · ${lblOf(defs.when, sel.when)}`;
    setText(toggle, `${tag} ${open ? '▴' : '▾'}`);
    toggle.setAttribute('aria-expanded', String(open));
    toggle.disabled = disabled;
    toggle.hidden = !visible;
    panel.hidden = !visible || !open;
    for (const { axis, seg } of rows) {
      const cur = sel[axis];
      for (const ch of seg.children) {
        const b = ch as HTMLButtonElement;
        b.setAttribute('aria-pressed', String(b.dataset['value'] === cur));
        b.disabled = disabled;
      }
    }
  };

  toggle.addEventListener('click', () => {
    if (disabled || !visible) return;
    open = !open;
    paint();
    onChange();
  }, { signal });

  return {
    toggle,
    panel,
    selection: () => ({ ...sel }),
    willSave: () => visible && sel.when !== 'once',
    setVisible(v: boolean): void {
      if (visible === v) return;
      visible = v;
      if (!v) open = false;
      paint();
    },
    sync(prompt: PermissionScopePrompt, dis: boolean): void {
      disabled = dis;
      defs = buildPermissionScopeOptions(prompt);
      if (!defs.what.some((o) => o.key === sel.what)) sel.what = 'exact';
      if (!touchedWhere || !defs.where.some((o) => o.key === sel.where)) sel.where = defs.where[0]!.key;
      if (!defs.when.some((o) => o.key === sel.when)) sel.when = 'once';
      const nextSig = (['what', 'where', 'when'] as const)
        .map((a) => defs[a].map((o) => `${o.key}:${o.label}`).join(','))
        .join('|');
      if (nextSig !== optsSig) {
        optsSig = nextSig;
        for (const { axis, seg } of rows) {
          const btns = defs[axis].map((opt) => {
            const b = mkEl<HTMLButtonElement>(doc, 'button', 'stp-sc-opt');
            b.type = 'button';
            b.dataset['scopeAxis'] = axis;
            b.dataset['value'] = opt.key;
            b.textContent = opt.label;
            if (opt.title) b.title = opt.title;
            b.addEventListener('click', () => {
              if (disabled) return;
              if (axis === 'what') {
                sel.what = opt.key as PermissionWhatKey;
                if (sel.what !== 'exact' && sel.when === 'once') {
                  sel.when = defs.when.some((o) => o.key === 'session') ? 'session' : '1h';
                }
              } else if (axis === 'where') {
                sel.where = opt.key as PermissionWhereKey;
                touchedWhere = true;
              } else {
                sel.when = opt.key as PermissionWhenKey;
              }
              paint();
              onChange();
            }, { signal });
            return b;
          });
          seg.replaceChildren(...btns);
        }
      }
      paint();
    },
  };
}
