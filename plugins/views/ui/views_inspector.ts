// plugins/views/ui/views_inspector.ts — Views M3 evolution, linking, overlays, and owns_trigger UX.

import { defineCheckbox } from '@imp/components/checkbox';
import { type ImpConfirmGate, defineConfirmGate } from '@imp/components/confirm_gate';
import type { SelectOption } from '@imp/components/select';
import { formatCount } from '@imp/core/format';
import { isPlainObject, isProtoKey } from '@imp/core/mount';
import { type ViewsHub, offlineOneWayError } from './views_api.js';
import { appendInspectDetails, openClassEditorDialog, openDeleteClassDialog, openForkClassDialog } from './views_dialogs.js';
import {
  type ViewsActionRunner, el, mkBadge, mkButton, mkCallout, mkCheckbox, mkDetails, mkInput, mkLabeled,
  mkSelect, mkTextarea, shouldPreserveDom, syncChildren, syncSelect,
} from './views_dom.js';
import {
  ERR_OFFLINE_ONE_WAY, ERR_VIEW_CLASS_BUILTIN, checkLinkCycles, diffCapabilityManifests,
  effectiveInstanceVersion, isClassDeletable, isClassEditable, isClassForkable, isClassTainted,
  isLiveInstance, isPageBackedClass, isProjectedPageInstance, previewParamMigrations, readPrincipalSelection,
} from './views_model.js';
import type {
  JsonValue, ParamLinkBinding, StagedWideningDiff, ViewAnnotationItem, ViewClassGetResp,
  ViewClassRecord, ViewInstanceRecord, ViewRollupItem, ViewSavedFilterItem, ViewTriggerItem,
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
      variant: 'primary', action: 'upgrade-instance-lkg', disabled: offline,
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
        let ov: ReturnType<ViewsHub['overlayInstance']> | null = null;
        await runner.run(`up:${i.id}`, `Upgrading to v${c.lkg_version}\u2026`, async () => {
          ov = hub.overlayInstance(i.id, (cur) => {
            if (!cur) return null;
            const { pinned_class_version: _p, migration_notice: _m, ...rest } = cur.instance;
            return { ...cur, instance: { ...rest, upgrade_policy: 'follow_latest', param_values: next } };
          });
          const u = await hub.api.updateInstance({
            instance_id: i.id, expected_version: inst.node_version, upgrade_policy: 'follow_latest', param_values: next,
          }, opts.signal);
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
    action: 'emit-instance-selection', disabled: offline,
    onAction: async () => {
      const sid = selInp.value.trim(), pKey = opts.viewerPrincipal || 'human:owner';
      let ov: ReturnType<ViewsHub['overlayInstance']> | null = null;
      await runner.run(`sel:${i.id}`, sid ? `Selecting ${sid}\u2026` : 'Clearing\u2026', async () => {
        ov = hub.overlayInstance(i.id, (cur) => {
          if (!cur) return null;
          const sel = { ...cur.instance.selection };
          if (sid) sel[pKey] = [{ id: sid }]; else delete sel[pKey];
          return { ...cur, instance: { ...cur.instance, selection: sel } };
        });
        const r = await hub.api.selectInstance({ instance_id: i.id, ...(sid ? { selection: [{ id: sid }] } : { clear: true }) }, opts.signal);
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
    if (!offline && c.lifecycle !== 'trashed' && c.lifecycle !== 'deleted') {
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
  const c = cls.class, od = c.data_ownership.owned_data;
  const q = { class_id: c.id, ...(inst && { instance_id: inst.instance.id }) };
  const [aR, fR, rR, tR] = await Promise.all([
    od?.annotations_enabled ? hub.api.listAnnotations(q, signal).catch(() => null) : null,
    od?.saved_filters_enabled ? hub.api.listSavedFilters(q, signal).catch(() => null) : null,
    hub.api.listRollups(q, signal).catch(() => null),
    hub.api.listTriggers(q, signal).catch(() => null),
  ]);
  let anns: readonly ViewAnnotationItem[] = aR?.annotations ?? [];
  let flts: readonly ViewSavedFilterItem[] = fR?.saved_filters ?? [];
  const rols: readonly ViewRollupItem[] = rR?.rollups ?? [];
  let trgs: readonly ViewTriggerItem[] = tR?.triggers ?? [];

  const delBtn = (icon: 'x' | 'trash', ariaLabel: string, action: string, key: string, msg: string, apply: () => void, undo: () => void, rpc: () => Promise<unknown>) =>
    mkButton(doc, '', {
      variant: 'ghost', icon, ariaLabel, action,
      onAction: () => {
        void runner.run(key, `${msg}\u2026`, async () => {
          apply(); paint(); await rpc();
          return { value: true, toast: { tone: 'neutral', message: msg } };
        }, () => { undo(); paint(); });
      },
    });
  const mkList = (nodes: HTMLElement[], title: string, count: number, part: string): HTMLUListElement => {
    nodes.push(el(doc, 'h3', 'vw-subhead', `${title} (${formatCount(count)})`));
    const ul = el(doc, 'ul', 'vw-rev-list');
    ul.dataset['part'] = part;
    return ul;
  };
  const mkItem = (...meta: HTMLElement[]): HTMLLIElement => {
    const li = el(doc, 'li', 'vw-rev-item'), m = el(doc, 'div', 'vw-rev-meta');
    m.append(...meta); li.appendChild(m);
    return li;
  };

  const paint = (): void => {
    if (signal.aborted || !slot.isConnected || shouldPreserveDom(slot)) return;
    const nodes: HTMLElement[] = [], liveInst = inst && !inst.instance.detached_snapshot ? inst : undefined;
    const wasOpen = (part: string, fb: boolean): boolean => slot.querySelector<HTMLDetailsElement>(`details[data-part="${part}"]`)?.open ?? fb;
    if (od?.saved_filters_enabled) {
      const sfBody = el(doc, 'div', 'vw-stack');
      if (flts.length) {
        const chips = el(doc, 'div', 'vw-row-actions');
        chips.dataset['part'] = 'saved-filters-list';
        for (const it of flts) {
          const sf = it.saved_filter;
          chips.appendChild(liveInst ? mkButton(doc, sf.name, {
            action: `apply-saved-filter-${sf.id}`,
            onAction: async () => {
              const np = sf.param_values ? { ...liveInst.instance.param_values, ...sf.param_values } : undefined;
              let ov: ReturnType<ViewsHub['overlayInstance']> | null = null;
              await runner.run(`sfa:${sf.id}`, `Applying ${sf.name}\u2026`, async () => {
                ov = hub.overlayInstance(liveInst.instance.id, (cur) => cur
                  ? { ...cur, instance: { ...cur.instance, filter_state: sf.filters, ...(np && { param_values: np }) } } : null);
                const u = await hub.api.updateInstance({ instance_id: liveInst.instance.id, filter_state: sf.filters, ...(np && { param_values: np }) }, signal);
                ov.commit(u);
                return { value: u, toast: { tone: 'ok', message: `Applied "${sf.name}"` } };
              }, () => ov?.rollback());
            },
          }) : mkBadge(doc, sf.name, 'info'));
          if (!tainted) {
            const prev = flts;
            chips.appendChild(delBtn('x', `Delete filter ${sf.name}`, `delete-saved-filter-${sf.id}`, `sfd:${sf.id}`, `Removed "${sf.name}"`,
              () => { flts = prev.filter((x) => x.saved_filter.id !== sf.id); }, () => { flts = prev; },
              () => hub.api.deleteSavedFilter({ class_id: c.id, filter_id: sf.id, expected_version: it.node_version }, signal)));
          }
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
            void runner.run(`sfs:${name}`, `Saving "${name}"\u2026`, async () => {
              const r = await hub.api.saveSavedFilter({ class_id: c.id, instance_id: liveInst.instance.id, name, filters: liveInst.instance.filter_state }, signal);
              inp.value = ''; flts = [...flts, r.item]; paint();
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
        const li = mkItem(...(a.starred ? [mkBadge(doc, 'starred', 'ok')] : []), el(doc, 'span', 'vw-mono', a.target_id), el(doc, 'span', 'vw-muted', a.note || ''));
        if (!tainted) {
          const prev = anns;
          li.appendChild(delBtn('trash', `Delete annotation on ${a.target_id}`, `delete-annotation-${a.id}`, `ad:${a.id}`, 'Removed annotation',
            () => { anns = prev.filter((x) => x.annotation.id !== a.id); }, () => { anns = prev; },
            () => hub.api.deleteAnnotation({ class_id: c.id, annotation_id: a.id, expected_version: it.node_version }, signal)));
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
            void runner.run(`as:${tid}`, 'Saving annotation\u2026', async () => {
              const r = await hub.api.saveAnnotation({
                class_id: c.id, ...(inst && { instance_id: inst.instance.id }), target_id: tid, ...(note && { note }), starred: star.checked,
              }, signal);
              tInp.value = ''; nInp.value = ''; anns = [...anns, r.item]; paint();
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
    if (rols.length) {
      const ul = mkList(nodes, 'Rollups', rols.length, 'rollups-list');
      for (const { rollup: r } of rols) {
        ul.appendChild(mkItem(el(doc, 'span', 'vw-mono', r.name), el(doc, 'span', 'vw-muted', `${formatCount(r.rows.length)}/${formatCount(r.source_row_count)} · seq ${r.as_of_seq}`)));
      }
      nodes.push(ul);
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
      nodes.push(ul);
    }
    slot.hidden = !nodes.length;
    syncChildren(slot, nodes);
  };
  paint();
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

