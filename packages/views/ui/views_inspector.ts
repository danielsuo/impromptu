// packages/views/ui/views_inspector.ts — Views M3 evolution, linking, overlays, and owns_trigger UX.

import { defineCheckbox } from '@imp/components/checkbox';
import { type ImpConfirmGate, defineConfirmGate } from '@imp/components/confirm_gate';
import type { SelectOption } from '@imp/components/select';
import { dispatchCommand, dispatchProtocolVerb, isProtocolVerb } from '@imp/core/commands';
import { formatCount } from '@imp/core/format';
import type { CommitOp, JsonObject, NodeRecord, Precondition } from '@imp/core/idb';
import { isPlainObject, isProtoKey } from '@imp/core/mount';
import { effect, untrack } from '@imp/core/reactive';
import type { OutboxEntry, SyncTransport, TransportCommitResult } from '@imp/core/state';
import { type ViewsHub, offlineOneWayError } from './views_api.js';
import { appendInspectDetails, openClassEditorDialog, openDeleteClassDialog, openForkClassDialog } from './views_dialogs.js';
import {
  type ViewsActionRunner, el, mkBadge, mkButton, mkCallout, mkCheckbox, mkDetails, mkInput, mkLabeled,
  mkSelect, mkTextarea, queueViewsOp, shouldPreserveDom, syncChildren, syncCommitBadge, syncSelect,
} from './views_dom.js';
import {
  ERR_OFFLINE_ONE_WAY, ERR_VIEW_CLASS_BUILTIN, checkLinkCycles, diffCapabilityManifests,
  effectiveInstanceVersion, isClassDeletable, isClassEditable, isClassForkable, isClassTainted,
  isLiveInstance, isPageBackedClass, isProjectedPageInstance, parseJsonObject, parseViewsOp, previewParamMigrations, readPrincipalSelection,
} from './views_model.js';
import type {
  JsonValue, ParamLinkBinding, StagedWideningDiff, ViewAnnotationItem, ViewClassGetResp,
  ViewClassRecord, ViewInstanceRecord, ViewRecordItem, ViewRollupItem, ViewSavedFilterItem, ViewTriggerItem,
} from './views_types.js';

export function parseLinkBindingsInput(
  raw: string,
): { readonly ok: true; readonly value: readonly ParamLinkBinding[] } | { readonly ok: false; readonly error: string } {
  const s = raw.trim();
  if (!s) return { ok: true, value: [] };
  let parsed: unknown;
  try { parsed = JSON.parse(s); } catch (e) {
    return { ok: false, error: `Invalid link bindings JSON: ${e instanceof Error ? e.message : String(e)}` };
  }
  if (!Array.isArray(parsed)) return { ok: false, error: 'Link bindings must be a JSON array' };
  const out: ParamLinkBinding[] = [];
  for (const it of parsed) {
    if (!isPlainObject(it)) return { ok: false, error: 'Link binding must be an object' };
    const str = (k: string): string => (typeof it[k] === 'string' ? it[k].trim() : '');
    const sk = str('source_key'), tp = str('target_param'), fi = str('from_instance'), ti = str('target_instance');
    if (!sk || !tp || isProtoKey(sk) || isProtoKey(tp)) return { ok: false, error: 'source_key and target_param required' };
    out.push({ ...(fi && { from_instance: fi }), source_key: sk, ...(ti && { target_instance: ti }), target_param: tp });
  }
  return { ok: true, value: out };
}

const slotRow = (doc: Document, ...kids: HTMLElement[]): HTMLDivElement => {
  const s = el(doc, 'div', 'vw-row-actions');
  s.dataset['slot'] = 'actions';
  s.append(...kids);
  return s;
};

export function buildMigrationBanner(opts: {
  readonly doc: Document;
  readonly hub: ViewsHub;
  readonly runner: ViewsActionRunner;
  readonly signal: AbortSignal;
  readonly inst: ViewInstanceRecord;
  readonly cls: ViewClassRecord;
  readonly offline: boolean;
  readonly onOpenConfigure: () => void;
  readonly onUpdated: () => void;
}): HTMLElement | null {
  const { doc, hub, runner, inst, cls, offline } = opts;
  const i = inst.instance, c = cls.class, curVer = effectiveInstanceVersion(inst, cls);
  const hasNotice = Boolean(i.migration_notice), canUp = i.upgrade_policy === 'pin_version' && curVer < c.lkg_version;
  if (!hasNotice && !canUp) return null;
  const callout = mkCallout(
    doc,
    hasNotice ? 'warn' : 'info',
    hasNotice ? `View v${c.lkg_version}: parameter migration` : `v${c.lkg_version} available`,
    i.migration_notice || `Pinned to LKG v${curVer} (latest v${c.lkg_version}).`,
  );
  callout.dataset['part'] = 'migration-banner';
  const btns: HTMLElement[] = [];
  if (canUp) {
    btns.push(mkButton(doc, `Upgrade to v${c.lkg_version}`, {
      variant: 'primary', action: 'upgrade-instance-lkg', disabled: offline && !hub.outbox,
      onAction: async () => {
        const next: Record<string, JsonValue> = { ...previewParamMigrations(i.param_values, c.param_migrations, curVer, c.lkg_version) };
        for (const k of Object.keys(next)) if (!Object.hasOwn(c.params_schema, k)) delete next[k];
        for (const [k, def] of Object.entries(c.params_schema)) {
          const has = Object.hasOwn(next, k);
          if (!has || (def.enum?.length && !def.enum.some((ev) => JSON.stringify(ev) === JSON.stringify(next[k])))) {
            if (def.default !== undefined) next[k] = def.default;
            else if (def.enum?.length) next[k] = def.enum[0]!;
            else if (def.required) { opts.onOpenConfigure(); return; }
          }
        }
        const req = { instance_id: i.id, expected_version: inst.node_version, upgrade_policy: 'follow_latest' as const, param_values: next };
        if (hub.outbox) {
          const op = await queueViewsOp({
            doc, hub, signal: opts.signal, pending: `Upgrading to v${c.lkg_version}\u2026`, toasts: runner.toasts,
            enqueue: () => hub.enqueueUpdate(req, `Upgrade to v${c.lkg_version}`),
            done: () => ({ tone: 'ok', message: `Upgraded to v${c.lkg_version}` }),
          });
          if (op) opts.onUpdated();
          return;
        }
        let ov: ReturnType<ViewsHub['overlayInstance']> | null = null;
        await runner.run(`up:${i.id}`, `Upgrading to v${c.lkg_version}\u2026`, async () => {
          ov = hub.overlayInstance(i.id, (cur) => {
            if (!cur) return null;
            const { pinned_class_version: _p, migration_notice: _m, ...rest } = cur.instance;
            return { ...cur, instance: { ...rest, upgrade_policy: 'follow_latest', param_values: next } };
          });
          const u = await hub.api.updateInstance(req, opts.signal);
          opts.onUpdated();
          ov.commit(u);
          return { value: u, toast: { tone: 'ok', message: `Upgraded to v${c.lkg_version}` } };
        }, () => ov?.rollback());
      },
    }));
  }
  btns.push(mkButton(doc, 'Review & Migrate', { action: 'review-migrate-instance', onAction: opts.onOpenConfigure }));
  callout.appendChild(slotRow(doc, ...btns));
  return callout;
}

export function buildStagedWideningBanner(opts: {
  readonly doc: Document;
  readonly hub: ViewsHub;
  readonly runner: ViewsActionRunner;
  readonly signal: AbortSignal;
  readonly cls: ViewClassRecord;
  readonly diff?: StagedWideningDiff;
  readonly offline: boolean;
  readonly onSettled: () => void;
}): HTMLElement | null {
  const { doc, hub, runner, cls, diff, offline } = opts;
  const sv = cls.class.staged_version;
  if (sv === undefined) return null;
  if (typeof customElements !== 'undefined') defineConfirmGate();
  const wrap = el(doc, 'div', 'vw-stack');
  wrap.dataset['part'] = 'staged-widening-banner';
  const cd = diff ? diffCapabilityManifests(diff.before_capabilities, diff.after_capabilities) : null;
  const widened = diff?.widened_capabilities.join(', ') || 'widened capabilities';
  const parts = [`Instances stay on LKG v${cls.class.lkg_version} until approved.`];
  if (diff) {
    parts.push(`${diff.before_capabilities.capabilities.join(', ') || 'ui.read'} -> ${diff.after_capabilities.capabilities.join(', ') || 'ui.read'}.`);
    if (diff.prev_paradigm !== diff.staged_paradigm) parts.push(`Paradigm: ${diff.prev_paradigm} -> ${diff.staged_paradigm}.`);
    if (diff.added_sources?.length) parts.push(`Sources: +${diff.added_sources.join(', ')}.`);
    if (cd?.removed.length) parts.push(`Removed: ${cd.removed.join(', ')}.`);
  }
  const summary = parts.join(' ');
  const gate = doc.createElement('imp-confirm-gate') as ImpConfirmGate;
  Object.assign(gate, {
    variant: 'inline', tone: 'warn', reversibility: 'one-way', requireTrusted: true, hidden: true,
    title: diff?.confirm.title || `Approve staged v${sv} of '${cls.class.title}'`,
    description: `${summary} Widened: ${widened}.`,
    confirmLabel: diff?.confirm.confirm_label || `Approve v${sv}`,
    onCancel: () => { gate.hidden = true; },
    onConfirm: async () => {
      if (hub.isOffline()) throw offlineOneWayError('view_class_approve_staged');
      const r = await hub.api.approveStagedClass({ class_id: cls.class.id, staged_version: sv, expected_version: cls.node_version }, opts.signal);
      gate.hidden = true;
      opts.onSettled();
      hub.upsertClass(r.record);
      void hub.refresh({ force: true });
    },
  });
  gate.dataset['part'] = 'staged-widening-gate';
  const callout = mkCallout(doc, 'warn', `Staged v${sv} capability review (${widened})`, summary);
  callout.appendChild(slotRow(
    doc,
    mkButton(doc, `Review & approve v${sv}`, {
      variant: 'primary', action: 'open-staged-gate', disabled: offline,
      ...(offline && { title: `${ERR_OFFLINE_ONE_WAY}: offline` }),
      onAction: () => { gate.hidden = false; gate.open = true; },
    }),
    mkButton(doc, 'Discard staged', {
      variant: 'ghost', action: 'reject-staged-version', disabled: offline,
      onAction: () => {
        void runner.run(`rej:${cls.class.id}`, `Discarding v${sv}\u2026`, async () => {
          const r = await hub.api.approveStagedClass({
            class_id: cls.class.id, staged_version: sv, reject: true, expected_version: cls.node_version,
          }, opts.signal);
          opts.onSettled();
          hub.upsertClass(r.record);
          return { value: r, toast: { tone: 'neutral', message: `Discarded v${sv}` } };
        });
      },
    }),
  ));
  wrap.append(callout, gate);
  return wrap;
}

export interface LinkingControlsHandle {
  readonly el: HTMLElement;
  read(): { readonly ok: true; readonly follows?: string; readonly clearFollows?: boolean; readonly bindings?: readonly ParamLinkBinding[] }
    | { readonly ok: false; readonly error: string };
}

export function createLinkingControls(opts: {
  readonly doc: Document;
  readonly hub: ViewsHub;
  readonly runner: ViewsActionRunner;
  readonly signal: AbortSignal;
  readonly inst: ViewInstanceRecord;
  readonly offline: boolean;
  readonly viewerPrincipal?: string;
}): LinkingControlsHandle {
  const { doc, hub, runner, inst, offline } = opts;
  const i = inst.instance, snap = hub.snapshot.peek();
  const titles = new Map(snap.classes.map((c) => [c.class.id, c.class.title]));
  let followId = inst.follows_selection_of ?? '';
  const fOpts: SelectOption[] = [{ value: '', label: 'None' }];
  for (const s of snap.instances) {
    const si = s.instance;
    if (si.id !== i.id && isLiveInstance(s) && si.placement.workbench_id === i.placement.workbench_id) {
      fOpts.push({ value: si.id, label: `${si.title_override || titles.get(si.class_id) || si.class_id} (${si.id.slice(0, 10)})` });
    }
  }
  if (followId && !fOpts.some((o) => o.value === followId)) fOpts.push({ value: followId, label: followId });
  const followSel = mkSelect(doc, 'Follow selection of', 'inst-follows-selection', (v) => { followId = v; });
  syncSelect(followSel, fOpts, followId);
  const linkTa = mkTextarea(doc, {
    label: 'Parameter links JSON', part: 'inst-link-bindings', rows: 3,
    value: i.link_bindings?.length ? JSON.stringify(i.link_bindings, null, 2) : '',
  });
  const curSel = readPrincipalSelection(i, opts.viewerPrincipal)[0]?.id ?? '';
  const selInp = mkInput(doc, {
    label: 'Active selection ID', part: 'inst-selection-id',
    value: curSel, placeholder: 'Selection ID',
  });
  const selRow = el(doc, 'div', 'vw-inline-bar');
  selRow.append(selInp, mkButton(doc, 'Emit selection', {
    action: 'emit-instance-selection', disabled: offline && !hub.outbox,
    onAction: async () => {
      const sid = selInp.value.trim(), pKey = opts.viewerPrincipal || 'human:owner';
      const req = { instance_id: i.id, ...(sid ? { selection: [{ id: sid }] } : { clear: true }) };
      if (hub.outbox) {
        await queueViewsOp({
          doc, hub, signal: opts.signal, pending: sid ? `Selecting ${sid}\u2026` : 'Clearing\u2026', toasts: runner.toasts,
          enqueue: () => hub.enqueueSelect(req, pKey, sid ? `Select ${sid}` : 'Clear selection'),
          done: () => ({ tone: 'neutral', message: sid ? `Selected ${sid}` : 'Selection cleared', durationMs: 1800 }),
        });
        return;
      }
      let ov: ReturnType<ViewsHub['overlayInstance']> | null = null;
      await runner.run(`sel:${i.id}`, sid ? `Selecting ${sid}\u2026` : 'Clearing\u2026', async () => {
        ov = hub.overlayInstance(i.id, (cur) => {
          if (!cur) return null;
          const sel = { ...cur.instance.selection };
          if (sid) sel[pKey] = [{ id: sid }]; else delete sel[pKey];
          return { ...cur, instance: { ...cur.instance, selection: sel } };
        });
        const r = await hub.api.selectInstance(req, opts.signal);
        ov.commit(r.record);
        return { value: r, toast: { tone: 'neutral', message: sid ? `Selected ${sid}` : 'Selection cleared', durationMs: 1800 } };
      }, () => ov?.rollback());
    },
  }));
  const body = el(doc, 'div', 'vw-stack');
  body.append(
    mkLabeled(doc, 'Follow selection of', followSel),
    mkLabeled(doc, 'Parameter links (JSON)', linkTa),
    mkLabeled(doc, 'Broadcast selection', selRow),
  );
  const box = mkDetails(doc, 'linking-controls', 'Cross-view linking', Boolean(followId || i.link_bindings?.length || curSel), body);
  return {
    el: box,
    read() {
      const p = parseLinkBindingsInput(linkTa.value);
      if (!p.ok) return p;
      const cyc = checkLinkCycles(hub.snapshot.peek().instances, i.id, p.value, followId || null);
      if (!cyc.ok) return cyc;
      const lbsChg = JSON.stringify(p.value) !== JSON.stringify(i.link_bindings ?? []);
      const folChg = followId !== (inst.follows_selection_of ?? '');
      return {
        ok: true,
        ...(folChg ? (followId ? { follows: followId } : { clearFollows: true }) : {}),
        ...(lbsChg && { bindings: p.value }),
      };
    },
  };
}

export function renderInspectPane(opts: {
  readonly doc: Document;
  readonly pane: HTMLElement;
  readonly hub: ViewsHub;
  readonly runner: ViewsActionRunner;
  readonly signal: AbortSignal;
  readonly cls: ViewClassRecord;
  readonly inst?: ViewInstanceRecord;
  readonly detail: ViewClassGetResp | null;
  readonly offline: boolean;
  readonly pageSlug: string;
  readonly navigate: (next: Record<string, unknown>, replace?: boolean) => void;
  readonly refreshPages: () => Promise<void>;
  readonly closeDetail: () => void;
  readonly doRevert: (cls: ViewClassRecord, targetVersion: number) => Promise<void>;
  readonly onResetDetail: () => void;
}): void {
  const { doc, pane, hub, runner, signal, cls, inst, detail: det, offline } = opts;
  if (pane.childElementCount > 0 && shouldPreserveDom(pane)) return;
  if (typeof customElements !== 'undefined') defineCheckbox();
  const c = cls.class, pageBacked = isPageBackedClass(c), tainted = isClassTainted(c), deletable = isClassDeletable(c, cls.owner);
  const sameCls = pane.dataset['classId'] === c.id;
  pane.dataset['classId'] = c.id;
  const isOpen = (part: string): boolean => sameCls && Boolean(pane.querySelector<HTMLDetailsElement>(`details[data-part="${part}"]`)?.open);
  const specOpen = isOpen('spec-details'), revOpen = isOpen('revisions-details');
  const wrap = el(doc, 'div', 'vw-stack');
  const staged = buildStagedWideningBanner({
    doc, hub, runner, signal, cls, offline, ...(det?.staged_diff && { diff: det.staged_diff }), onSettled: opts.onResetDetail,
  });
  if (staged) wrap.appendChild(staged);

  const actRow = el(doc, 'div', 'vw-row-actions');
  if (c.lifecycle === 'trashed') {
    actRow.appendChild(mkButton(doc, 'Restore view', {
      variant: 'primary', action: 'restore-class', disabled: offline,
      onAction: () => {
        void runner.run(`restore:${c.id}`, `Restoring ${c.slug}\u2026`, async () => {
          const r = await hub.api.restoreClass(c.id, cls.node_version, signal);
          hub.upsertClass(r.record);
          void opts.refreshPages();
          return { value: r, toast: { tone: 'ok', message: `Restored ${c.slug}` } };
        });
      },
    }));
  } else {
    if (isClassEditable(c, cls.owner)) {
      actRow.appendChild(mkButton(doc, 'Edit', {
        ariaLabel: 'Edit view', action: 'edit-class', disabled: offline,
        onAction: () => openClassEditorDialog({ doc, hub, signal, existing: cls }),
      }));
    }
    if (isClassForkable(c)) {
      actRow.appendChild(mkButton(doc, 'Fork', {
        ariaLabel: 'Fork view', action: 'fork-class', disabled: offline,
        onAction: () => openForkClassDialog({
          doc, hub, signal, source: cls,
          ...(inst && !isProjectedPageInstance(inst, cls) && { instance: inst }),
          onForked: (rec, reb) => opts.navigate({ view: 'views', view_id: reb ? reb.instance.id : rec.class.id }),
        }),
      }));
    }
    if (c.prev_version !== undefined && isClassEditable(c, cls.owner)) {
      const pv = c.prev_version;
      actRow.appendChild(mkButton(doc, `Revert to v${pv}`, {
        action: 'revert-class', disabled: offline, onAction: () => { void opts.doRevert(cls, pv); },
      }));
    }
    if (deletable) {
      const delBtn = mkButton(doc, 'Delete\u2026', {
        variant: 'danger', ariaLabel: 'Delete view', action: 'delete-class', disabled: offline,
        ...(offline && { title: `${ERR_OFFLINE_ONE_WAY}: offline` }),
        onAction: () => openDeleteClassDialog({
          doc, hub, signal, target: cls, returnFocus: delBtn,
          onDeleted: () => { void opts.refreshPages(); if (!inst || opts.pageSlug) opts.closeDetail(); },
        }),
      });
      actRow.appendChild(delBtn);
    }
  }
  if (actRow.childElementCount) wrap.appendChild(actRow);
  if (!deletable && (c.origin === 'builtin' || c.origin === 'plugin' || cls.owner === 'local:widgets')) {
    const msg = cls.owner === 'local:widgets'
      ? `Unmirrored widget files cannot be deleted here (${ERR_VIEW_CLASS_BUILTIN}); fork or remove the file directly.`
      : `Compiled ${c.origin} views cannot be deleted (${ERR_VIEW_CLASS_BUILTIN}); disable the plugin in config.`;
    wrap.appendChild(el(doc, 'p', 'vw-muted', msg));
  }
  let overlaySlot: HTMLElement | undefined;
  if (!pageBacked && c.paradigm !== 'imp.module@1') {
    overlaySlot = el(doc, 'div', 'vw-stack');
    overlaySlot.dataset['part'] = 'overlays-inspector';
    overlaySlot.hidden = true;
    if ((!offline || hub.outbox) && c.lifecycle !== 'trashed' && c.lifecycle !== 'deleted') {
      void mountOverlays(doc, overlaySlot, hub, runner, signal, cls, inst, tainted);
    }
  }
  appendInspectDetails(doc, wrap, c, det, offline, specOpen, (v) => { void opts.doRevert(cls, v); }, overlaySlot, revOpen);
  syncChildren(pane, [wrap]);
}

async function mountOverlays(
  doc: Document, slot: HTMLElement, hub: ViewsHub, runner: ViewsActionRunner,
  signal: AbortSignal, cls: ViewClassRecord, inst: ViewInstanceRecord | undefined, tainted: boolean,
): Promise<void> {
  const c = cls.class, od = c.data_ownership.owned_data, colls = od?.record_collections ?? [];
  const cached = hub.getCachedOverlays?.(c.id);
  let baseAnns: readonly ViewAnnotationItem[] = cached?.annotations ?? [];
  let baseFlts: readonly ViewSavedFilterItem[] = cached?.saved_filters ?? [];
  let baseRecs: readonly ViewRecordItem[] = cached?.records ?? [];
  let rols: readonly ViewRollupItem[] = [];
  let trgs: readonly ViewTriggerItem[] = [];
  let activeColl = colls[0]?.name ?? '';

  const mkCommit = (id: string): HTMLElement[] => {
    const cb = hub.commitBadgeFor?.(id) ?? null;
    if (!cb) return [];
    const b = mkBadge(doc, '');
    b.dataset['part'] = 'commit-badge';
    syncCommitBadge(b, cb);
    return [b];
  };
  const readOv = () => {
    const lc = hub.getCachedOverlays?.(c.id);
    const instRid = inst ? (hub.resolveInstanceId?.(inst.instance.id) ?? inst.instance.id) : '';
    const inInst = (iid?: string): boolean => !instRid || !iid || (hub.resolveInstanceId?.(iid) ?? iid) === instRid;
    const flts = (hub.projectOverlays ? hub.projectOverlays('sf', c.id, lc?.saved_filters ?? baseFlts, (x) => x.saved_filter.id) : baseFlts)
      .filter((x) => inInst(x.saved_filter.instance_id));
    const anns = (hub.projectOverlays ? hub.projectOverlays('ann', c.id, lc?.annotations ?? baseAnns, (x) => x.annotation.id) : baseAnns)
      .filter((x) => inInst(x.annotation.instance_id));
    const recs = hub.projectOverlays ? hub.projectOverlays('rec', c.id, lc?.records ?? baseRecs, (x) => x.record.id) : baseRecs;
    return { flts, anns, recs };
  };
  const ep = hub.scopeEpoch();
  const mkUndo = (
    op: OutboxEntry,
    cascade: boolean,
    doneMsg: string,
    inverse: (id: string, inOutbox: boolean) => (() => Promise<OutboxEntry | null>) | null,
  ) => async (): Promise<void> => {
    if (hub.scopeEpoch() !== ep) return;
    if (await hub.cancelPendingOp(op.clientOpId, cascade)) return;
    const cur = hub.outbox?.outbox.peek().find((e) => e.clientOpId === op.clientOpId);
    if (cur && (cur.status === 'conflict' || cur.status === 'failed' || cur.status === 'unknown')) return;
    const id = parseViewsOp(op)?.targetId;
    const run = id ? inverse(id, Boolean(cur && cur.status !== 'acked')) : null;
    if (!run) return;
    const uSig = signal.aborted ? AbortSignal.timeout(15_000) : signal;
    await queueViewsOp({
      doc, hub, signal: uSig, pending: `${doneMsg}\u2026`,
      ...(!signal.aborted && { toasts: runner.toasts }),
      enqueue: run,
      done: () => ({ tone: 'neutral', message: doneMsg }),
    });
  };
  const delBtn = (
    icon: 'x' | 'trash', ariaLabel: string, action: string, key: string, msg: string,
    apply: () => void, undo: () => void, rpc: () => Promise<unknown>,
    enq?: () => Promise<OutboxEntry | null>,
    restore?: { readonly msg: string; readonly has: (id: string) => boolean; readonly run: () => Promise<OutboxEntry | null> },
  ) =>
    mkButton(doc, '', {
      variant: 'ghost', icon, ariaLabel, action,
      onAction: () => {
        if (hub.outbox && enq) {
          void queueViewsOp({
            doc, hub, signal, pending: `${msg}\u2026`, toasts: runner.toasts,
            enqueue: enq,
            done: (op) => ({
              tone: 'neutral', message: msg, durationMs: 6000,
              ...(restore && {
                undo: mkUndo(op, false, restore.msg, (id) => (restore.has(id) ? null : restore.run)),
                undoLabel: 'Undo',
              }),
            }),
          });
          return;
        }
        void runner.run(key, `${msg}\u2026`, async () => {
          apply(); paint(); await rpc();
          return { value: true, toast: { tone: 'neutral', message: msg } };
        }, () => { undo(); paint(); });
      },
    });
  const mkList = (nodes: HTMLElement[], title: string, count: number, part: string): HTMLUListElement => {
    const sec = el(doc, 'section', 'vw-stack');
    sec.dataset['impStickySection'] = '1';
    const h = el(doc, 'h3', 'vw-subhead imp-section-sticky-head', `${title} (${formatCount(count)})`);
    h.dataset['impStickyHead'] = '1';
    h.dataset['impStickyCollapsed'] = 'false';
    const ul = el(doc, 'ul', 'vw-rev-list');
    ul.dataset['part'] = part;
    sec.append(h, ul);
    nodes.push(sec);
    return ul;
  };
  const mkItem = (...meta: HTMLElement[]): HTMLLIElement => {
    const li = el(doc, 'li', 'vw-rev-item'), m = el(doc, 'div', 'vw-rev-meta');
    m.append(...meta); li.appendChild(m);
    return li;
  };

  const paint = (): void => {
    if (signal.aborted || !slot.isConnected || shouldPreserveDom(slot)) return;
    const { flts, anns, recs } = readOv();
    const nodes: HTMLElement[] = [], liveInst = inst && !inst.instance.detached_snapshot ? inst : undefined;
    const wasOpen = (part: string, fb: boolean): boolean => slot.querySelector<HTMLDetailsElement>(`details[data-part="${part}"]`)?.open ?? fb;
    if (od?.saved_filters_enabled) {
      const sfBody = el(doc, 'div', 'vw-stack');
      if (flts.length) {
        const chips = el(doc, 'div', 'vw-row-actions');
        chips.dataset['part'] = 'saved-filters-list';
        for (const it of flts) {
          const sf = it.saved_filter;
          const wrap = el(doc, 'div', 'vw-rev-meta');
          wrap.dataset['filterId'] = sf.id;
          wrap.appendChild(liveInst ? mkButton(doc, sf.name, {
            action: `apply-saved-filter-${sf.id}`,
            onAction: async () => {
              const np = sf.param_values ? { ...liveInst.instance.param_values, ...sf.param_values } : undefined;
              const req = { instance_id: liveInst.instance.id, filter_state: sf.filters, ...(np && { param_values: np }) };
              if (hub.outbox) {
                await queueViewsOp({
                  doc, hub, signal, pending: `Applying ${sf.name}\u2026`, toasts: runner.toasts,
                  enqueue: () => hub.enqueueUpdate(req, `Apply "${sf.name}"`),
                  done: () => ({ tone: 'ok', message: `Applied "${sf.name}"` }),
                });
                return;
              }
              let ov: ReturnType<ViewsHub['overlayInstance']> | null = null;
              await runner.run(`sfa:${sf.id}`, `Applying ${sf.name}\u2026`, async () => {
                ov = hub.overlayInstance(liveInst.instance.id, (cur) => cur
                  ? { ...cur, instance: { ...cur.instance, filter_state: sf.filters, ...(np && { param_values: np }) } } : null);
                const u = await hub.api.updateInstance(req, signal);
                ov.commit(u);
                return { value: u, toast: { tone: 'ok', message: `Applied "${sf.name}"` } };
              }, () => ov?.rollback());
            },
          }) : mkBadge(doc, sf.name, 'info'));
          wrap.append(...mkCommit(sf.id));
          if (!tainted) {
            const prev = baseFlts;
            wrap.appendChild(delBtn('x', `Delete filter ${sf.name}`, `delete-saved-filter-${sf.id}`, `sfd:${sf.id}`, `Removed "${sf.name}"`,
              () => { baseFlts = prev.filter((x) => x.saved_filter.id !== sf.id); }, () => { baseFlts = prev; },
              () => hub.api.deleteSavedFilter({ class_id: c.id, filter_id: sf.id, expected_version: it.node_version }, signal),
              () => hub.enqueueSavedFilterDelete({ class_id: c.id, filter_id: sf.id, ...(it.node_version > 0 && { expected_version: it.node_version }) }),
              {
                msg: `Restored "${sf.name}"`,
                has: (id) => readOv().flts.some((x) => x.saved_filter.id === id),
                run: () => hub.enqueueSavedFilterSave({
                  class_id: c.id, filter_id: sf.id, ...(sf.instance_id && { instance_id: sf.instance_id }),
                  name: sf.name, filters: sf.filters,
                  ...(sf.param_values && { param_values: sf.param_values }),
                  ...(sf.pinned !== undefined && { pinned: sf.pinned }),
                }),
              }));
          }
          chips.appendChild(wrap);
        }
        sfBody.appendChild(chips);
      }
      if (liveInst && !tainted) {
        const inp = mkInput(doc, { label: 'Preset name', part: 'saved-filter-name', placeholder: 'Save filter as\u2026' });
        const row = el(doc, 'div', 'vw-inline-bar');
        row.append(inp, mkButton(doc, 'Save filter', {
          action: 'save-filter-preset',
          onAction: () => {
            const name = inp.value.trim();
            if (!name) return;
            const req = { class_id: c.id, instance_id: liveInst.instance.id, name, filters: liveInst.instance.filter_state };
            if (hub.outbox) {
              inp.value = '';
              void queueViewsOp({
                doc, hub, signal, pending: `Saving "${name}"\u2026`, toasts: runner.toasts,
                enqueue: () => hub.enqueueSavedFilterSave(req),
                done: (op) => ({
                  tone: 'ok', message: `Saved "${name}"`, durationMs: 6000, undoLabel: 'Undo',
                  undo: mkUndo(op, true, `Removed "${name}"`, (id, inOb) => {
                    const hit = readOv().flts.find((x) => x.saved_filter.id === id);
                    if (!hit && !inOb) return null;
                    return () => hub.enqueueSavedFilterDelete({ class_id: c.id, filter_id: id, ...(hit && hit.node_version > 0 && { expected_version: hit.node_version }) });
                  }),
                }),
              });
              return;
            }
            void runner.run(`sfs:${name}`, `Saving "${name}"\u2026`, async () => {
              const r = await hub.api.saveSavedFilter(req, signal);
              inp.value = ''; baseFlts = [...baseFlts, r.item]; paint();
              return { value: r, toast: { tone: 'ok', message: `Saved "${name}"` } };
            });
          },
        }));
        sfBody.appendChild(row);
      }
      if (sfBody.childElementCount) {
        nodes.push(mkDetails(doc, 'saved-filters-details', `Saved filters (${formatCount(flts.length)})`, wasOpen('saved-filters-details', flts.length > 0), sfBody));
      }
    }
    if (od?.annotations_enabled) {
      const annBody = el(doc, 'div', 'vw-stack'), ul = el(doc, 'ul', 'vw-rev-list');
      ul.dataset['part'] = 'annotations-list';
      for (const it of anns) {
        const a = it.annotation;
        const li = mkItem(...(a.starred ? [mkBadge(doc, 'starred', 'ok')] : []), el(doc, 'span', 'vw-mono', a.target_id), el(doc, 'span', 'vw-muted', a.note || ''), ...mkCommit(a.id));
        li.dataset['annotationId'] = a.id;
        if (!tainted) {
          const prev = baseAnns;
          li.appendChild(delBtn('trash', `Delete annotation on ${a.target_id}`, `delete-annotation-${a.id}`, `ad:${a.id}`, 'Removed annotation',
            () => { baseAnns = prev.filter((x) => x.annotation.id !== a.id); }, () => { baseAnns = prev; },
            () => hub.api.deleteAnnotation({ class_id: c.id, annotation_id: a.id, expected_version: it.node_version }, signal),
            () => hub.enqueueAnnotationDelete({ class_id: c.id, annotation_id: a.id, ...(it.node_version > 0 && { expected_version: it.node_version }) }),
            {
              msg: 'Restored annotation',
              has: (id) => readOv().anns.some((x) => x.annotation.id === id),
              run: () => hub.enqueueAnnotationSave({
                class_id: c.id, annotation_id: a.id, ...(a.instance_id && { instance_id: a.instance_id }),
                target_id: a.target_id,
                ...(a.note !== undefined && { note: a.note }),
                ...(a.starred !== undefined && { starred: a.starred }),
                ...(a.labels?.length && { labels: [...a.labels] }),
              }),
            }));
        }
        ul.appendChild(li);
      }
      if (anns.length) annBody.appendChild(ul);
      if (!tainted) {
        const tInp = mkInput(doc, { label: 'Target node ID', part: 'annotation-target', placeholder: 'Target ID' });
        const nInp = mkInput(doc, { label: 'Annotation note', part: 'annotation-note', placeholder: 'Note' });
        const star = mkCheckbox(doc, 'Star', 'annotation-starred', true);
        const row = el(doc, 'div', 'vw-inline-bar');
        row.append(tInp, nInp, star, mkButton(doc, 'Annotate', {
          action: 'save-annotation',
          onAction: () => {
            const tid = tInp.value.trim(), note = nInp.value.trim();
            if (!tid) return;
            const req = { class_id: c.id, ...(inst && { instance_id: inst.instance.id }), target_id: tid, ...(note && { note }), starred: star.checked };
            if (hub.outbox) {
              tInp.value = ''; nInp.value = '';
              void queueViewsOp({
                doc, hub, signal, pending: 'Saving annotation\u2026', toasts: runner.toasts,
                enqueue: () => hub.enqueueAnnotationSave(req),
                done: (op) => ({
                  tone: 'ok', message: 'Annotation saved', durationMs: 6000, undoLabel: 'Undo',
                  undo: mkUndo(op, true, 'Removed annotation', (id, inOb) => {
                    const hit = readOv().anns.find((x) => x.annotation.id === id);
                    if (!hit && !inOb) return null;
                    return () => hub.enqueueAnnotationDelete({ class_id: c.id, annotation_id: id, ...(hit && hit.node_version > 0 && { expected_version: hit.node_version }) });
                  }),
                }),
              });
              return;
            }
            void runner.run(`as:${tid}`, 'Saving annotation\u2026', async () => {
              const r = await hub.api.saveAnnotation(req, signal);
              tInp.value = ''; nInp.value = ''; baseAnns = [...baseAnns, r.item]; paint();
              return { value: r, toast: { tone: 'ok', message: 'Annotation saved' } };
            });
          },
        }));
        annBody.appendChild(row);
      }
      if (annBody.childElementCount) {
        nodes.push(mkDetails(doc, 'annotations-details', `Annotations (${formatCount(anns.length)})`, wasOpen('annotations-details', anns.length > 0), annBody));
      }
    }
    if (colls.length) {
      const recBody = el(doc, 'div', 'vw-stack'), ul = el(doc, 'ul', 'vw-rev-list');
      ul.dataset['part'] = 'records-list';
      for (const it of recs) {
        const r = it.record;
        const li = mkItem(mkBadge(doc, r.collection, 'neutral', 'outline'), el(doc, 'span', 'vw-mono', r.id), el(doc, 'span', 'vw-muted', JSON.stringify(r.data)), ...mkCommit(r.id));
        li.dataset['recordId'] = r.id;
        if (!tainted) {
          const prev = baseRecs;
          li.appendChild(delBtn('trash', `Delete record ${r.id}`, `delete-record-${r.id}`, `rd:${r.id}`, 'Removed record',
            () => { baseRecs = prev.filter((x) => x.record.id !== r.id); }, () => { baseRecs = prev; },
            () => hub.api.deleteRecord({ class_id: c.id, record_id: r.id, expected_version: it.node_version }, signal),
            () => hub.enqueueRecordDelete({ class_id: c.id, record_id: r.id, ...(it.node_version > 0 && { expected_version: it.node_version }) }),
            {
              msg: 'Restored record',
              has: (id) => readOv().recs.some((x) => x.record.id === id),
              run: () => hub.enqueueRecordSave({ class_id: c.id, record_id: r.id, collection: r.collection, data: r.data }),
            }));
        }
        ul.appendChild(li);
      }
      if (recs.length) recBody.appendChild(ul);
      if (!tainted) {
        if (!colls.some((x) => x.name === activeColl)) activeColl = colls[0]!.name;
        const collSel = colls.length > 1 ? mkSelect(doc, 'Collection', 'record-collection', (v) => { activeColl = v; }) : null;
        if (collSel) syncSelect(collSel, colls.map((x) => ({ value: x.name, label: x.name })), activeColl);
        const dInp = mkInput(doc, { label: 'Record JSON', part: 'record-data', placeholder: '{"title":"..."}' });
        const row = el(doc, 'div', 'vw-inline-bar');
        row.append(...(collSel ? [collSel] : []), dInp, mkButton(doc, 'Add record', {
          action: 'save-record',
          onAction: () => {
            const p = parseJsonObject('Record data', dInp.value, false);
            if (!p.ok) { runner.toasts.emit({ tone: 'warn', message: p.error, durationMs: 3500 }); return; }
            const req = { class_id: c.id, collection: activeColl, data: p.value };
            if (hub.outbox) {
              dInp.value = '';
              void queueViewsOp({
                doc, hub, signal, pending: 'Saving record\u2026', toasts: runner.toasts,
                enqueue: () => hub.enqueueRecordSave(req),
                done: (op) => ({
                  tone: 'ok', message: 'Record saved', durationMs: 6000, undoLabel: 'Undo',
                  undo: mkUndo(op, true, 'Removed record', (id, inOb) => {
                    const hit = readOv().recs.find((x) => x.record.id === id);
                    if (!hit && !inOb) return null;
                    return () => hub.enqueueRecordDelete({ class_id: c.id, record_id: id, ...(hit && hit.node_version > 0 && { expected_version: hit.node_version }) });
                  }),
                }),
              });
              return;
            }
            void runner.run(`rs:${activeColl}`, 'Saving record\u2026', async () => {
              const r = await hub.api.saveRecord(req, signal);
              dInp.value = ''; baseRecs = [...baseRecs, r.item]; paint();
              return { value: r, toast: { tone: 'ok', message: 'Record saved' } };
            });
          },
        }));
        recBody.appendChild(row);
      }
      if (recBody.childElementCount) {
        nodes.push(mkDetails(doc, 'records-details', `Records (${formatCount(recs.length)})`, wasOpen('records-details', recs.length > 0), recBody));
      }
    }
    if (rols.length) {
      const ul = mkList(nodes, 'Rollups', rols.length, 'rollups-list');
      for (const { rollup: r } of rols) {
        ul.appendChild(mkItem(el(doc, 'span', 'vw-mono', r.name), el(doc, 'span', 'vw-muted', `${formatCount(r.rows.length)}/${formatCount(r.source_row_count)} · seq ${r.as_of_seq}`)));
      }
    }
    if (trgs.length) {
      const ul = mkList(nodes, 'Triggers', trgs.length, 'triggers-list');
      for (const t of trgs) {
        const li = mkItem(
          el(doc, 'span', 'vw-mono', t.name),
          mkBadge(doc, t.sleeping ? `sleeping (${t.sleep_reason ?? 'idle'})` : 'active', t.sleeping ? 'neutral' : 'ok'),
          el(doc, 'span', 'vw-muted', `${t.every_secs}s · ${t.active_attachments} open`),
        );
        if (!tainted) {
          const prev = trgs;
          li.appendChild(delBtn('trash', `Delete trigger ${t.name}`, `delete-trigger-${t.name}`, `td:${t.trigger_id}`, `Reaped "${t.name}"`,
            () => { trgs = prev.filter((x) => x.trigger_id !== t.trigger_id); }, () => { trgs = prev; },
            () => hub.api.deleteTrigger({ trigger_id: t.trigger_id, class_id: c.id, expected_version: t.node_version }, signal)));
        }
        ul.appendChild(li);
      }
    }
    slot.hidden = !nodes.length;
    syncChildren(slot, nodes);
    slot.dispatchEvent(new CustomEvent('imp-open-change', { bubbles: true, composed: true, detail: { open: true } }));
  };

  paint();
  if (hub.outbox) {
    effect(() => {
      void hub.outboxRev.value;
      untrack(paint);
    }, { signal, lane: 'P0' });
  }
  if (!hub.isOffline()) {
    const q = { class_id: c.id, ...(inst && { instance_id: inst.instance.id }) };
    const [aR, fR, recR, rR, tR] = await Promise.all([
      od?.annotations_enabled ? hub.api.listAnnotations(q, signal).catch(() => null) : null,
      od?.saved_filters_enabled ? hub.api.listSavedFilters(q, signal).catch(() => null) : null,
      colls.length ? hub.api.listRecords({ class_id: c.id }, signal).catch(() => null) : null,
      hub.api.listRollups(q, signal).catch(() => null),
      hub.api.listTriggers(q, signal).catch(() => null),
    ]);
    if (signal.aborted || !slot.isConnected) return;
    if (aR) baseAnns = aR.annotations;
    if (fR) baseFlts = fR.saved_filters;
    if (recR) baseRecs = recR.records;
    if (rR) rols = rR.rollups;
    if (tR) trgs = tR.triggers;
    if (aR || fR || recR) {
      hub.setCachedOverlays?.(c.id, {
        ...(aR && { annotations: baseAnns }),
        ...(fR && { saved_filters: baseFlts }),
        ...(recR && { records: baseRecs }),
      });
    }
    paint();
  }
}

export function bindTriggerPresence(hub: ViewsHub, instanceId: string, clientId: string): () => void {
  let active = false;
  const ac = new AbortController();
  const cid = clientId.replace(/[^A-Za-z0-9_-]/g, '_').slice(0, 64) || 'views_ui';
  if (!hub.isOffline()) {
    void hub.api.setTriggerPresence({ instance_id: instanceId, client_id: cid, subscribed: true }, ac.signal)
      .then((r) => { active = r.triggers.length > 0; }).catch(() => {});
  }
  return () => {
    ac.abort();
    if (active && !hub.isOffline()) {
      void hub.api.setTriggerPresence({ instance_id: instanceId, client_id: cid, subscribed: false }, new AbortController().signal).catch(() => {});
    }
  };
}

const ACT_SEG_RE = /^[a-z][a-z0-9_-]{0,62}$/;

/** Dispatches a Direct-Store Views widget action (protocol verb via `dispatchProtocolVerb` or legacy `dispatchCommand`). */
export async function runViewsDirectAction(
  req: { readonly clientOpId: string; readonly commandId: string; readonly method: string; readonly args: JsonObject; readonly door: string; readonly signal?: AbortSignal },
  ao: { readonly classId?: string; readonly tainted?: boolean; readonly confirmed?: boolean } | undefined,
  io: {
    readonly storeId: string;
    readonly viewer: string;
    readonly offline: boolean;
    readonly approvedAtMs: number;
    mkErr(code: string, msg: string, status?: number): Error;
    read(q: Record<string, unknown>, sig: AbortSignal): Promise<Record<string, unknown>>;
    commit(opId: string, pre: readonly Precondition[], ops: readonly CommitOp[], sig: AbortSignal): Promise<Record<string, unknown>>;
  },
): Promise<unknown> {
  if (ao?.tainted && req.door !== 'read') throw io.mkErr('E_TAINT_BLOCKED', `Tainted view cannot run '${req.commandId}'.`, 403);
  if (req.door === 'one-way' && io.offline) throw io.mkErr('E_OFFLINE_ONE_WAY', `E_OFFLINE_ONE_WAY: '${req.commandId}' is blocked while offline.`);
  const isPv = isProtocolVerb(req.method) && 'target_ref' in req.args && 'expected_rev' in req.args;
  const [plugin, kind, ...rest] = req.method.split('.'), action = rest.join('.');
  if (!isPv && (!plugin || !kind || !action || !ACT_SEG_RE.test(plugin) || !ACT_SEG_RE.test(kind))) {
    throw io.mkErr('E_INVALID_ACTION', `Invalid action '${req.method}'`, 400);
  }
  const sig = req.signal ?? new AbortController().signal;
  const door = req.door === 'one-way' || req.door === 'one_way' ? 'one_way' : req.door === 'read' ? 'read' : 'two_way';
  const normViewer = io.viewer.includes(':') ? io.viewer : `human:${io.viewer}`;
  let res: Record<string, unknown> = {};
  const transport: SyncTransport = {
    connect() {},
    async read(_s, q, rs) {
      const n = q.kind === 'node' ? (await io.read({ Node: { id: q.id } }, rs))['Node'] : null;
      return { kind: 'node', node: (isPlainObject(n) ? n : null) as NodeRecord | null, asOfSeq: 0 } as never;
    },
    async commit(cr, commitSig): Promise<TransportCommitResult> {
      res = await io.commit(cr.clientOpId, cr.preconditions, cr.ops, commitSig);
      const headSeq = typeof res['head_seq'] === 'number' ? res['head_seq'] : 0;
      return { ok: true, headSeq, ...(res['deduped'] === true ? { deduplicated: true } : {}) };
    },
  };
  const approval = door === 'one_way' && ao?.confirmed
    ? { approvedBy: normViewer, approvalRef: 'inline-confirmed', approvedAtMs: io.approvedAtMs }
    : undefined;
  if (isPv) {
    if (req.method.startsWith('decision.')) await import('@imp/components/decision_card.js');
    const vr = await dispatchProtocolVerb(transport, {
      storeId: io.storeId || 'default',
      verb: req.method,
      assignee: 'agent:lead',
      target_ref: typeof req.args['target_ref'] === 'string' ? req.args['target_ref'] : '',
      expected_rev: Number(req.args['expected_rev']),
      params: (isPlainObject(req.args['params']) ? req.args['params'] : {}) as JsonObject,
      door,
      tainted: ao?.tainted,
      confirmed: ao?.confirmed,
      approval,
      actor: normViewer,
      clientOpId: req.clientOpId,
    }, sig);
    if (!vr.ok) throw io.mkErr(vr.code, vr.message, vr.status);
    return res;
  }
  const params: JsonObject = {
    ...req.args,
    ...(ao?.classId !== undefined ? { class_id: ao.classId } : {}),
    ...(ao?.confirmed ? { confirmed: true } : {}),
  };
  await dispatchCommand(transport, {
    storeId: io.storeId || 'default',
    op: req.method,
    assignee: 'agent:lead',
    door,
    params,
    clientOpId: req.clientOpId,
    extraTags: [`door:${req.door}`, `plugin:${plugin}`],
    ...(approval && { approval }),
  }, sig);
  return res;
}

