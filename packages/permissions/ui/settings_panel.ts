// Settings → Permissions rule-manager panel: default autonomy selector and
// saved (What, Where, When) rule rows with single-retry CAS revocation.

import '@imp/components/button.js';
import type { ImpButton } from '@imp/components/button.js';
import '@imp/components/select.js';
import type { ImpSelect } from '@imp/components/select.js';
import type {
  AgentPermissionPolicyId,
  PermissionRulesSnapshot,
  PermissionsSettingsPanelHandle,
  PermissionsSettingsPanelOptions,
  SavedPermissionRule,
} from '@imp/components/decision_commit.js';
import {
  DEFAULT_PERMISSION_POLICY,
  PERMISSION_POLICY_OPTIONS,
  formatPermissionRuleRow,
  isPermissionPolicyId,
} from './policy.js';

export type { PermissionsSettingsPanelHandle, PermissionsSettingsPanelOptions };

const TOOL_ACCESS_SYNC_EVENT = 'imp-tool-access-sync';

interface PanelDom {
  readonly wrap: HTMLDivElement;
  readonly select: ImpSelect;
  readonly err: HTMLParagraphElement;
  readonly list: HTMLDivElement;
  readonly empty: HTMLParagraphElement;
}

/** Mounts the lazy Settings → Permissions rule-manager panel inside `panel`. */
export function mountPermissionsSettingsPanel(
  panel: HTMLElement,
  opts: PermissionsSettingsPanelOptions,
): PermissionsSettingsPanelHandle {
  const doc = panel.ownerDocument;
  const ac = new AbortController();
  const sig = ac.signal;
  if (opts.signal.aborted) ac.abort();
  else opts.signal.addEventListener('abort', () => ac.abort(), { once: true, signal: sig });

  let snap: PermissionRulesSnapshot | null = null;
  let dirty = true;
  let loading = false;
  let busy = false;
  let revokingId: string | null = null;
  let pendingPolicy: AgentPermissionPolicyId | null = null;
  let error = '';
  let loadGen = 0;
  let resetGen = 0;
  let isOpen = false;
  let dom: PanelDom | null = null;

  const configuredPolicy = (): AgentPermissionPolicyId => {
    const raw = opts.getConfiguredPolicy();
    return isPermissionPolicyId(raw) ? raw : DEFAULT_PERMISSION_POLICY;
  };

  const ensureDom = (): PanelDom => {
    if (dom) return dom;
    const wrap = doc.createElement('div');
    wrap.className = 'imp-wb-perm';
    wrap.dataset['part'] = 'permissions-panel';

    const defRow = doc.createElement('div');
    defRow.className = 'imp-wb-perm-def';
    const defMeta = doc.createElement('div');
    defMeta.className = 'imp-wb-perm-def-meta';
    const defLbl = doc.createElement('span');
    defLbl.className = 'imp-wb-perm-lbl';
    defLbl.textContent = 'Default autonomy';
    const defSub = doc.createElement('p');
    defSub.className = 'imp-wb-perm-sub';
    defSub.textContent = 'Fallback when no rule matches. Deny rules always win.';
    defMeta.append(defLbl, defSub);

    const select = doc.createElement('imp-select') as ImpSelect;
    select.size = 'sm';
    select.dataset['part'] = 'permissions-default-select';
    select.setAttribute('aria-label', 'Default autonomy');
    select.options = PERMISSION_POLICY_OPTIONS.map((o) => ({ value: o.value, label: o.label }));
    select.value = configuredPolicy();
    select.addEventListener('imp-change', () => {
      const next = select.value;
      if (!isPermissionPolicyId(next) || busy) return;
      const stored = next === configuredPolicy() ? null : next;
      void mutate((cur) => ({ defaultPolicy: stored, rules: cur.rules }), null, next);
    }, { signal: sig });
    defRow.append(defMeta, select);

    const err = doc.createElement('p');
    err.className = 'imp-wb-perm-err';
    err.dataset['part'] = 'permissions-error';
    err.setAttribute('role', 'alert');
    err.hidden = true;

    const list = doc.createElement('div');
    list.className = 'imp-wb-perm-list';
    list.dataset['part'] = 'permissions-rules-list';
    list.setAttribute('role', 'list');
    list.hidden = true;

    const empty = doc.createElement('p');
    empty.className = 'imp-wb-perm-empty';
    empty.dataset['part'] = 'permissions-empty';

    wrap.append(defRow, err, list, empty);
    panel.replaceChildren(wrap);
    dom = { wrap, select, err, list, empty };
    return dom;
  };

  const paint = (): void => {
    if (sig.aborted) return;
    const nowMs = opts.now();
    const active = (snap?.rules ?? [])
      .map((rule) => ({ rule, fmt: formatPermissionRuleRow(rule, nowMs) }))
      .filter((x) => !x.fmt.expired);
    if (snap) {
      opts.onCues(active.length ? { status: `${active.length} ${active.length === 1 ? 'rule' : 'rules'}` } : {});
    }
    const d = dom;
    if (!d) return;
    const effPolicy = pendingPolicy ?? snap?.defaultPolicy ?? configuredPolicy();
    if (d.select.value !== effPolicy) d.select.value = effPolicy;
    d.select.disabled = busy || !snap;
    d.err.hidden = !error;
    d.err.textContent = error;

    if (!snap) {
      d.list.hidden = true;
      d.list.replaceChildren();
      d.empty.hidden = Boolean(error);
      d.empty.textContent = loading ? 'Loading saved rules…' : 'No saved permission rules.';
      return;
    }
    if (active.length === 0) {
      d.list.hidden = true;
      d.list.replaceChildren();
      d.empty.hidden = false;
      d.empty.textContent = 'No saved permission rules.';
      return;
    }
    d.empty.hidden = true;
    d.list.hidden = false;
    const rows = active.map(({ rule, fmt }) => {
      const row = doc.createElement('div');
      row.className = 'imp-wb-perm-row';
      row.dataset['part'] = 'permission-rule-row';
      row.dataset['ruleId'] = rule.id;
      row.setAttribute('role', 'listitem');
      const txt = doc.createElement('span');
      txt.className = 'imp-wb-perm-txt';
      txt.dataset['part'] = 'permission-rule-summary';
      txt.title = fmt.title;
      const whatEl = doc.createElement('strong');
      whatEl.textContent = fmt.what;
      txt.replaceChildren(whatEl, ` · ${fmt.where} · ${fmt.when}`);
      const btn = doc.createElement('imp-button') as ImpButton;
      btn.size = 'sm';
      btn.variant = 'ghost';
      btn.dataset['action'] = 'revoke-permission-rule';
      btn.dataset['ruleId'] = rule.id;
      const revoking = busy && revokingId === rule.id;
      btn.disabled = busy;
      btn.loading = revoking;
      btn.textContent = revoking ? 'Revoking…' : 'Revoke';
      btn.setAttribute('aria-label', `Revoke rule ${fmt.summary}`);
      btn.addEventListener('imp-action', () => {
        if (busy) return;
        void mutate(
          (cur) => ({ defaultPolicy: cur.defaultPolicy, rules: cur.rules.filter((r) => r.id !== rule.id) }),
          rule.id,
        );
      }, { signal: sig });
      row.append(txt, btn);
      return row;
    });
    d.list.replaceChildren(...rows);
  };

  const refresh = async (): Promise<void> => {
    if (sig.aborted) return;
    const gen = ++loadGen;
    const rGen = resetGen;
    loading = true;
    error = '';
    paint();
    try {
      const loaded = await opts.api.load(sig);
      if (sig.aborted || gen !== loadGen || rGen !== resetGen) return;
      snap = loaded;
      dirty = false;
      loading = false;
      paint();
      opts.onLayout();
    } catch (err) {
      if (sig.aborted || gen !== loadGen || rGen !== resetGen) return;
      dirty = false;
      loading = false;
      error = err instanceof Error ? err.message : String(err);
      paint();
    }
  };

  const mutate = async (
    fn: (cur: PermissionRulesSnapshot) => {
      readonly defaultPolicy: AgentPermissionPolicyId | null;
      readonly rules: readonly SavedPermissionRule[];
    },
    targetId: string | null,
    optimisticPolicy: AgentPermissionPolicyId | null = null,
  ): Promise<void> => {
    if (busy || sig.aborted) return;
    const rGen = resetGen;
    busy = true;
    revokingId = targetId;
    pendingPolicy = optimisticPolicy;
    error = '';
    paint();
    try {
      let cur = snap ?? await opts.api.load(sig);
      for (let attempt = 0; attempt < 2; attempt++) {
        const next = fn(cur);
        const res = await opts.api.save(cur.version, next, sig);
        if (sig.aborted || rGen !== resetGen) return;
        if (res.ok) {
          snap = { version: res.version ?? cur.version + 1, defaultPolicy: next.defaultPolicy, rules: next.rules };
          dirty = false;
          error = '';
          break;
        }
        if (res.conflict && attempt === 0) {
          cur = await opts.api.load(sig);
          if (sig.aborted || rGen !== resetGen) return;
          continue;
        }
        error = res.error;
        break;
      }
    } catch (err) {
      if (sig.aborted || rGen !== resetGen) return;
      error = err instanceof Error ? err.message : String(err);
    } finally {
      if (!sig.aborted && rGen === resetGen) {
        busy = false;
        revokingId = null;
        pendingPolicy = null;
        paint();
        opts.onLayout();
      }
    }
  };

  if (!sig.aborted) {
    doc.addEventListener?.(TOOL_ACCESS_SYNC_EVENT, (ev) => {
      const d = (ev as CustomEvent<unknown>).detail;
      if (typeof d !== 'object' || d === null || (d as Record<string, unknown>)['kind'] !== 'resolved') return;
      dirty = true;
      if (isOpen) void refresh();
    }, { signal: sig });
  }

  return {
    sync(open: boolean): void {
      isOpen = open;
      if (!open || sig.aborted) return;
      ensureDom();
      paint();
      if (dirty && !loading) void refresh();
    },
    refresh,
    reset(): void {
      resetGen++;
      loadGen++;
      snap = null;
      dirty = true;
      loading = false;
      busy = false;
      revokingId = null;
      pendingPolicy = null;
      error = '';
      opts.onCues({});
      if (dom) paint();
    },
    markDirtyOnError(): void {
      if (error) dirty = true;
    },
    dispose(): void {
      if (sig.aborted) return;
      ac.abort();
      if (dom) {
        dom.wrap.remove();
        dom = null;
      }
    },
  };
}
