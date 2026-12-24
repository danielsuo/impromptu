// plugins/views/ui/views_dialogs.ts — Lifecycle dialogs for Views: create/edit class (with
// capability-widening <imp-confirm-gate>), fork class, per-tier move/resize, and 3-phase
// <imp-confirm-gate>-guarded class deletion with upfront impact preview.

import { defineCheckbox } from '@imp/components/checkbox';
import { type ImpConfirmGate, defineConfirmGate } from '@imp/components/confirm_gate';
import type { ImpDialog } from '@imp/components/dialog';
import '@imp/components/dialog';
import type { SelectOption } from '@imp/components/select';
import { defineTextarea } from '@imp/components/textarea';
import { createWorkingToasts, toast } from '@imp/components/toast';
import { mintClientOpId } from '@imp/core/dispatch';
import { defaultUndoStack } from '@imp/core/doors';
import { formatBytes, formatCount } from '@imp/core/format';
import { effect } from '@imp/core/reactive';
import { type ViewsHub, offlineOneWayError } from './views_api.js';
import {
  createViewsActionRunner,
  el,
  ensureViewsComponents,
  mkBadge,
  mkButton,
  mkCheckbox,
  mkInput,
  mkLabeled,
  mkSelect,
  mkTextarea,
  setBoolAttr,
  setText,
  syncChildren,
  syncSelect,
} from './views_dom.js';
import {
  DEFAULT_SOFT_CLOSE_TTL_MS,
  ERR_OFFLINE_ONE_WAY,
  ERR_PLAN_STALE,
  ERR_VIEW_CLASS_IN_USE,
  MAX_DASHBOARD_COLS,
  MAX_DASHBOARD_ROWS,
  VIEW_PARADIGMS,
  VIEW_SURFACES,
  buildResizeMove,
  checkViewSourcesLimit,
  defaultPageSlugForClass,
  formatErrorMessage,
  formatSharedSource,
  isAbortError,
  isValidPageSlug,
  isValidSlug,
  isViewConflictError,
  parseJsonObject,
  parseViewErrorCode,
  resolveTierPlacement,
  starterSpecForParadigm,
  viewErrorStatus,
} from './views_model.js';
import type {
  ClassDeletionPlan,
  DataDeletionPolicy,
  InstanceDeletionPolicy,
  PageNavMode,
  SizeSlot,
  ViewClassRecord,
  ViewClassSaveReq,
  ViewInstanceMoveReq,
  ViewInstanceRecord,
  ViewParadigm,
  ViewSurface,
  ViewportTier,
} from './views_types.js';

const PARADIGM_OPTS: readonly SelectOption[] = VIEW_PARADIGMS.map((p) => ({ value: p, label: p }));
const SIZE_OPTS: readonly SelectOption[] = [
  { value: 'sm', label: 'Small (1 col)' },
  { value: 'md', label: 'Medium (2 cols)' },
  { value: 'lg', label: 'Large (4 cols)' },
];
const INSTANCE_POLICY_OPTS: readonly SelectOption[] = [
  { value: 'block_if_active', label: 'Block if active (default)' },
  { value: 'detach_snapshot', label: 'Detach read-only snapshot' },
  { value: 'cascade_remove', label: 'Cascade remove instances' },
];
const DATA_POLICY_OPTS: readonly SelectOption[] = [
  { value: 'retain', label: 'Retain owned data (default)' },
  { value: 'trash_then_purge', label: 'Move to trash (7d TTL)' },
  { value: 'export_then_purge', label: 'Export then move to trash' },
  { value: 'purge_now', label: 'Purge immediately (typed slug)' },
];
const SURFACE_OPTS: readonly SelectOption[] = VIEW_SURFACES.map((s) => ({ value: s, label: s }));
const spanOpts = (max: number, unit: string): SelectOption[] =>
  Array.from({ length: max }, (_, i) => ({ value: String(i + 1), label: `${i + 1} ${unit}${i === 0 ? '' : 's'}` }));

function mountModal(
  doc: Document,
  parentSignal: AbortSignal,
  opts: { readonly title: string; readonly description: string; readonly part: string; readonly size?: 'sm' | 'md' | 'lg' },
): { readonly dlg: ImpDialog; readonly body: HTMLDivElement; readonly actions: HTMLDivElement; readonly ac: AbortController; close(): void } {
  ensureViewsComponents();
  if (typeof customElements !== 'undefined') {
    defineCheckbox();
    defineConfirmGate();
    defineTextarea();
  }
  const ac = new AbortController();
  const dlg = doc.createElement('imp-dialog') as ImpDialog;
  dlg.className = 'vw-dialog';
  dlg.dataset['part'] = opts.part;
  dlg.size = opts.size ?? 'md';
  dlg.title = opts.title;
  dlg.description = opts.description;
  const body = el(doc, 'div', 'vw-dialog-body');
  const actions = el(doc, 'div', 'vw-dialog-actions');
  actions.setAttribute('data-slot', 'actions');
  dlg.append(body, actions);

  let closed = false;
  const close = (): void => {
    if (closed) return;
    closed = true;
    ac.abort();
    if (dlg.open) dlg.open = false;
    dlg.remove();
  };
  dlg.addEventListener('imp-close', (e) => { if (e.target === dlg) close(); }, { signal: ac.signal });
  parentSignal.addEventListener('abort', close, { once: true, signal: ac.signal });
  doc.body.appendChild(dlg);
  dlg.open = true;
  return { dlg, body, actions, ac, close };
}

function mkErrorLine(doc: Document, part = 'dialog-error'): HTMLParagraphElement {
  const p = el(doc, 'p', 'vw-err');
  p.dataset['part'] = part;
  p.setAttribute('role', 'alert');
  p.hidden = true;
  return p;
}

function showErr(p: HTMLElement, msg: string | null): void {
  setText(p, msg ?? '');
  p.hidden = !msg;
}

export function openClassEditorDialog(opts: {
  readonly doc: Document;
  readonly hub: ViewsHub;
  readonly signal: AbortSignal;
  readonly existing?: ViewClassRecord;
  readonly onSaved?: (rec: ViewClassRecord) => void;
}): void {
  const { doc, hub, existing } = opts;
  const cls = existing?.class;
  const modal = mountModal(doc, opts.signal, {
    title: cls ? `Edit ${cls.title}` : 'New View Class',
    description: cls
      ? `Save a new verified revision of ${cls.slug} (current v${cls.class_version}, LKG v${cls.lkg_version}).`
      : 'Create a versioned View Class with a verified declarative, Markdown, or sandboxed frame spec.',
    part: 'views-editor-dialog',
    size: 'lg',
  });

  let paradigm: ViewParadigm = cls?.paradigm ?? 'imp.view@1';
  let sizeSlot: SizeSlot = cls?.default_size_slot ?? 'md';
  let specTouched = Boolean(cls);

  const slugInp = mkInput(doc, {
    label: 'Slug',
    part: 'class-slug',
    value: cls?.slug ?? '',
    placeholder: 'task-pulse',
    disabled: Boolean(cls),
    spellcheck: false,
  });
  const titleInp = mkInput(doc, {
    label: 'Title',
    part: 'class-title',
    value: cls?.title ?? '',
    placeholder: 'Task Pulse',
  });
  const descInp = mkInput(doc, {
    label: 'Description',
    part: 'class-description',
    value: cls?.description ?? '',
    placeholder: 'Short operational purpose',
  });
  const summaryInp = mkInput(doc, {
    label: 'Revision summary',
    part: 'class-summary',
    placeholder: cls ? 'What changed in this revision' : 'Initial revision',
  });
  const specTa = mkTextarea(doc, {
    label: 'Spec JSON',
    part: 'class-spec',
    rows: 10,
    value: JSON.stringify(cls ? cls.spec : starterSpecForParadigm(paradigm, 'my-view', 'My View'), null, 2),
  });
  specTa.addEventListener('imp-input', () => { specTouched = true; }, { signal: modal.ac.signal });

  const parSel = mkSelect(doc, 'Paradigm', 'class-paradigm', (val) => {
    paradigm = val as ViewParadigm;
    if (!specTouched && !cls) {
      specTa.value = JSON.stringify(starterSpecForParadigm(paradigm, slugInp.value, titleInp.value), null, 2);
    }
  });
  syncSelect(parSel, PARADIGM_OPTS, paradigm);

  const sizeSel = mkSelect(doc, 'Default size', 'class-size-slot', (val) => { sizeSlot = val as SizeSlot; });
  syncSelect(sizeSel, SIZE_OPTS, sizeSlot);

  const row1 = el(doc, 'div', 'vw-form-grid');
  row1.append(
    mkLabeled(doc, 'Slug', slugInp, cls ? 'Immutable class identifier.' : 'Lowercase letters, digits, - or _ (1–48).'),
    mkLabeled(doc, 'Title', titleInp),
  );
  const row2 = el(doc, 'div', 'vw-form-grid');
  row2.append(mkLabeled(doc, 'Paradigm', parSel), mkLabeled(doc, 'Default size', sizeSel));

  const errEl = mkErrorLine(doc);
  const widenGate = doc.createElement('imp-confirm-gate') as ImpConfirmGate;
  widenGate.variant = 'inline';
  widenGate.tone = 'warn';
  widenGate.reversibility = 'one-way';
  widenGate.requireTrusted = true;
  widenGate.dataset['part'] = 'widening-confirm-gate';
  widenGate.hidden = true;
  widenGate.addEventListener('imp-close', (e) => e.stopPropagation(), { signal: modal.ac.signal });

  modal.body.append(
    row1,
    row2,
    mkLabeled(doc, 'Description', descInp),
    mkLabeled(doc, 'Spec JSON', specTa, 'imp.view@1 allows at most 1 source per widget (OD-6(A)).'),
    mkLabeled(doc, 'Revision summary', summaryInp),
    errEl,
    widenGate,
  );

  let busy = false;
  const saveBtn = mkButton(doc, cls ? 'Save revision' : 'Create class', {
    variant: 'primary',
    size: 'md',
    action: 'save-class',
    onAction: () => { void submit(false, existing?.node_version); },
  });
  const cancelBtn = mkButton(doc, 'Cancel', { size: 'md', action: 'cancel-dialog', onAction: modal.close });
  modal.actions.append(cancelBtn, saveBtn);

  const submit = async (approveWidening: boolean, expectedVersion: number | undefined): Promise<void> => {
    if (busy) return;
    showErr(errEl, null);
    const slug = (cls?.slug ?? slugInp.value).trim();
    const title = titleInp.value.trim();
    if (!isValidSlug(slug)) { showErr(errEl, 'Slug must match [a-z][a-z0-9_-]{0,47}.'); return; }
    if (!title) { showErr(errEl, 'Title is required.'); return; }
    const parsed = parseJsonObject('Spec JSON', specTa.value);
    if (!parsed.ok) { showErr(errEl, parsed.error); return; }
    const srcChk = checkViewSourcesLimit(paradigm, parsed.value);
    if (!srcChk.ok) { showErr(errEl, srcChk.message); return; }
    if (approveWidening && hub.isOffline()) throw offlineOneWayError('approve_widening');

    const req: ViewClassSaveReq = {
      slug,
      title,
      paradigm,
      spec: parsed.value,
      default_size_slot: sizeSlot,
      ...(paradigm === 'imp.frame@1' && (!cls || cls.paradigm !== 'imp.frame@1')
        ? { supported_surfaces: ['grid', 'pane', 'split', 'page'] as const }
        : {}),
      ...(descInp.value.trim() || cls ? { description: descInp.value.trim() } : {}),
      ...(summaryInp.value.trim() ? { summary: summaryInp.value.trim() } : {}),
      ...(expectedVersion !== undefined ? { expected_version: expectedVersion } : {}),
      ...(approveWidening ? { approve_widening: true } : {}),
    };
    busy = true;
    setBoolAttr(saveBtn, 'loading', true);
    setBoolAttr(saveBtn, 'disabled', true);
    try {
      const resp = await hub.api.saveClass(req, modal.ac.signal);
      hub.upsertClass(resp.record);
      if (resp.staged_for_approval && !approveWidening) {
        const widened = (resp.widened_capabilities ?? []).join(', ') || 'new capabilities';
        widenGate.hidden = false;
        widenGate.title = 'Approve widened capabilities';
        widenGate.description = `Staged revision requests additional capabilities: ${widened}. Existing instances stay on LKG v${resp.record.class.lkg_version} until approved.`;
        widenGate.confirmLabel = 'Approve & apply';
        widenGate.onConfirm = async () => {
          await submit(true, resp.record.node_version);
        };
        widenGate.onCancel = () => {
          widenGate.hidden = true;
          modal.close();
        };
        widenGate.open = true;
        return;
      }
      void hub.refresh({ force: true });
      toast({
        document: doc,
        tone: 'ok',
        message: resp.created ? `Created ${resp.record.class.title}` : `Saved ${resp.record.class.title} v${resp.record.class.class_version}`,
      });
      modal.close();
      opts.onSaved?.(resp.record);
    } catch (err) {
      if (isAbortError(err)) return;
      if (approveWidening) throw err;
      showErr(errEl, formatErrorMessage(err));
    } finally {
      busy = false;
      setBoolAttr(saveBtn, 'loading', false);
      setBoolAttr(saveBtn, 'disabled', false);
    }
  };
}

export function openForkClassDialog(opts: {
  readonly doc: Document;
  readonly hub: ViewsHub;
  readonly signal: AbortSignal;
  readonly source: ViewClassRecord;
  readonly instance?: ViewInstanceRecord;
  readonly onForked?: (rec: ViewClassRecord, rebound?: ViewInstanceRecord) => void;
}): void {
  const { doc, hub, source, instance } = opts;
  const modal = mountModal(doc, opts.signal, {
    title: `Fork ${source.class.title}`,
    description: `Create an independent v1 View Class derived from ${source.class.slug}.`,
    part: 'views-fork-dialog',
    size: 'sm',
  });
  const slugInp = mkInput(doc, {
    label: 'New slug',
    part: 'fork-slug',
    value: `${source.class.slug.slice(0, 42)}-fork`,
    spellcheck: false,
  });
  const titleInp = mkInput(doc, {
    label: 'New title',
    part: 'fork-title',
    value: `${source.class.title} (Fork)`,
  });
  const rebindCb = instance
    ? mkCheckbox(doc, 'Rebind this instance to the forked class', 'fork-rebind', true)
    : null;
  const errEl = mkErrorLine(doc);
  modal.body.append(mkLabeled(doc, 'New slug', slugInp), mkLabeled(doc, 'Title', titleInp));
  if (rebindCb) modal.body.appendChild(rebindCb);
  modal.body.appendChild(errEl);

  const forkBtn = mkButton(doc, 'Fork class', {
    variant: 'primary',
    size: 'md',
    action: 'confirm-fork',
    onAction: async () => {
      showErr(errEl, null);
      const newSlug = slugInp.value.trim();
      if (!isValidSlug(newSlug)) { showErr(errEl, 'Slug must match [a-z][a-z0-9_-]{0,47}.'); return; }
      setBoolAttr(forkBtn, 'loading', true);
      setBoolAttr(forkBtn, 'disabled', true);
      try {
        const resp = await hub.api.forkClass({
          source_class_id: source.class.id,
          new_slug: newSlug,
          ...(titleInp.value.trim() ? { title: titleInp.value.trim() } : {}),
          ...(instance && rebindCb?.checked
            ? { rebind_instance_id: instance.instance.id, rebind_expected_version: instance.node_version }
            : {}),
        }, modal.ac.signal);
        hub.upsertClass(resp.record);
        if (resp.rebound_instance) hub.upsertInstance(resp.rebound_instance);
        void hub.refresh({ force: true });
        toast({ document: doc, tone: 'ok', message: `Forked to ${resp.record.class.slug}` });
        modal.close();
        opts.onForked?.(resp.record, resp.rebound_instance);
      } catch (err) {
        if (!isAbortError(err)) showErr(errEl, formatErrorMessage(err));
      } finally {
        setBoolAttr(forkBtn, 'loading', false);
        setBoolAttr(forkBtn, 'disabled', false);
      }
    },
  });
  modal.actions.append(mkButton(doc, 'Cancel', { size: 'md', onAction: modal.close }), forkBtn);
}

export function openMoveInstanceDialog(opts: {
  readonly doc: Document;
  readonly hub: ViewsHub;
  readonly signal: AbortSignal;
  readonly instance: ViewInstanceRecord;
  readonly title: string;
  readonly tier: ViewportTier;
  readonly onDuplicate?: () => void;
  readonly onMoved?: (rec: ViewInstanceRecord) => void;
}): void {
  const { doc, hub, instance, tier } = opts;
  const eff = resolveTierPlacement(instance.instance.placement, tier);
  const modal = mountModal(doc, opts.signal, {
    title: `Move & resize · ${opts.title}`,
    description: `Grid size and order changes save only to the '${tier}' viewport tier; other tiers stay untouched.`,
    part: 'views-move-dialog',
    size: 'sm',
  });

  let surface: ViewSurface = instance.instance.surface;
  let colSpan = Math.min(MAX_DASHBOARD_COLS, eff.grid.col_span);
  let rowSpan = Math.min(MAX_DASHBOARD_ROWS, eff.grid.row_span);

  const ownerCls = hub.snapshot.peek().classes.find((c) => c.class.id === instance.instance.class_id);
  const fallbackSlug = defaultPageSlugForClass(
    ownerCls?.class.slug ?? instance.instance.class_id.replace(/^vc_/, ''),
  );
  let pageSlug = instance.instance.placement.page_slug ?? fallbackSlug;
  let pageNav: PageNavMode = instance.instance.placement.page_nav ?? 'none';

  const pageSlugInp = mkInput(doc, {
    label: 'Page slug',
    part: 'move-page-slug',
    value: pageSlug,
    placeholder: fallbackSlug,
    spellcheck: false,
  });
  pageSlugInp.addEventListener('imp-input', () => { pageSlug = pageSlugInp.value.trim(); }, { signal: modal.ac.signal });
  const pageNavSel = mkSelect(doc, 'Navigation visibility', 'move-page-nav', (v) => {
    pageNav = v === 'primary' ? 'primary' : 'none';
  });
  syncSelect(pageNavSel, [
    { value: 'none', label: 'Omnibox & URL only (none)' },
    { value: 'primary', label: 'Pin to primary nav (primary)' },
  ], pageNav);
  const pageBox = el(doc, 'div', 'vw-form-grid');
  pageBox.dataset['part'] = 'move-page-options';
  pageBox.append(
    mkLabeled(doc, 'Page route (?view=)', pageSlugInp, 'Lowercase v_<slug> (max 32 chars).'),
    mkLabeled(doc, 'Primary navigation', pageNavSel),
  );
  pageBox.hidden = surface !== 'page';

  const baseSurfs = ownerCls?.class.supported_surfaces.length
    ? SURFACE_OPTS.filter((o) => ownerCls.class.supported_surfaces.includes(o.value as ViewSurface))
    : SURFACE_OPTS;
  const allowedSurfs = instance.instance.detached_snapshot
    ? baseSurfs.filter((o) => o.value !== 'page')
    : baseSurfs;
  const surfSel = mkSelect(doc, 'Surface', 'move-surface', (v) => {
    surface = v as ViewSurface;
    pageBox.hidden = surface !== 'page';
  });
  syncSelect(surfSel, allowedSurfs, surface);
  const colSel = mkSelect(doc, 'Column span', 'move-col-span', (v) => { colSpan = Number(v) || 1; });
  syncSelect(colSel, spanOpts(MAX_DASHBOARD_COLS, 'col'), String(colSpan));
  const rowSel = mkSelect(doc, 'Row span', 'move-row-span', (v) => { rowSpan = Number(v) || 1; });
  syncSelect(rowSel, spanOpts(MAX_DASHBOARD_ROWS, 'row'), String(rowSpan));

  const gridRow = el(doc, 'div', 'vw-form-grid');
  gridRow.append(mkLabeled(doc, `Width (${tier})`, colSel), mkLabeled(doc, `Height (${tier})`, rowSel));
  const errEl = mkErrorLine(doc);
  modal.body.append(mkLabeled(doc, 'Move to surface', surfSel), pageBox, gridRow);

  const extra = el(doc, 'div', 'vw-row-actions');
  if (opts.onDuplicate) {
    extra.appendChild(mkButton(doc, 'Duplicate', {
      icon: 'copy',
      action: 'duplicate-instance',
      onAction: () => { modal.close(); opts.onDuplicate?.(); },
    }));
  }
  const latestInstance = async (): Promise<ViewInstanceRecord> => {
    await hub.waitInstance(instance.instance.id);
    return hub.snapshot.peek().instances.find((r) => r.instance.id === instance.instance.id) ?? instance;
  };
  if (eff.hasTierOverride) {
    extra.appendChild(mkButton(doc, `Reset ${tier} override`, {
      variant: 'ghost',
      action: 'reset-tier',
      onAction: async () => {
        try {
          const cur = await latestInstance();
          if (modal.ac.signal.aborted) return;
          const resp = await hub.api.moveInstance({
            instance_id: cur.instance.id,
            expected_version: cur.node_version,
            clear_tier: tier,
          }, modal.ac.signal);
          hub.upsertInstance(resp.record);
          modal.close();
          opts.onMoved?.(resp.record);
        } catch (err) {
          if (!isAbortError(err)) showErr(errEl, formatErrorMessage(err));
        }
      },
    }));
  }
  if (extra.childNodes.length) modal.body.appendChild(extra);
  modal.body.appendChild(errEl);

  const applyBtn = mkButton(doc, 'Apply', {
    variant: 'primary',
    size: 'md',
    action: 'apply-move',
    onAction: async () => {
      showErr(errEl, null);
      const nextSlug = pageSlugInp.value.trim() || fallbackSlug;
      if (surface === 'page' && !isValidPageSlug(nextSlug)) {
        showErr(errEl, `Page slug '${nextSlug}' must match v_<slug> (lowercase, <= 32 chars, non-reserved).`);
        return;
      }
      setBoolAttr(applyBtn, 'loading', true);
      setBoolAttr(applyBtn, 'disabled', true);
      try {
        const cur = await latestInstance();
        if (modal.ac.signal.aborted) return;
        const resize = buildResizeMove(cur, tier, colSpan, rowSpan);
        const surfChanged = surface !== cur.instance.surface;
        const pageChanged =
          surface === 'page' &&
          (nextSlug !== (cur.instance.placement.page_slug ?? '') ||
            pageNav !== (cur.instance.placement.page_nav ?? 'none'));
        if (!resize && !surfChanged && !pageChanged) { modal.close(); return; }
        const req: ViewInstanceMoveReq = {
          instance_id: cur.instance.id,
          expected_version: cur.node_version,
          ...(surfChanged || pageChanged ? { surface } : {}),
          ...(surface === 'page' && (surfChanged || pageChanged) ? { page_slug: nextSlug, page_nav: pageNav } : {}),
          ...(resize?.tier_deltas ? { tier_deltas: resize.tier_deltas } : {}),
        };
        const resp = await hub.api.moveInstance(req, modal.ac.signal);
        hub.upsertInstance(resp.record);
        toast({ document: doc, tone: 'ok', message: `Updated ${tier} placement` });
        modal.close();
        opts.onMoved?.(resp.record);
      } catch (err) {
        if (!isAbortError(err)) showErr(errEl, formatErrorMessage(err));
      } finally {
        setBoolAttr(applyBtn, 'loading', false);
        setBoolAttr(applyBtn, 'disabled', false);
      }
    },
  });
  modal.actions.append(mkButton(doc, 'Cancel', { size: 'md', onAction: modal.close }), applyBtn);
}

/** Builds header action buttons for promoting, pinning/unpinning, opening, or demoting a `surface="page"` instance. */
export function buildPagePromotionButtons(opts: {
  readonly doc: Document;
  readonly hub: ViewsHub;
  readonly signal: AbortSignal;
  readonly instance: ViewInstanceRecord;
  readonly cls: ViewClassRecord | undefined;
  readonly offline: boolean;
  readonly onPromotedPage: boolean;
  readonly navigate: (next: Record<string, unknown>, replace?: boolean) => void;
  readonly refreshPages: () => Promise<void>;
}): HTMLElement[] {
  const { doc, hub, signal, instance: inst, cls, offline, onPromotedPage, navigate, refreshPages } = opts;
  const out: HTMLElement[] = [];
  const runner = mkInstRunner(doc, hub, signal);
  const runMove = async (
    key: string,
    pending: string,
    req: ViewInstanceMoveReq,
    msg: string,
    after?: (rec: ViewInstanceRecord) => void,
  ): Promise<void> => {
    await runner.run(key, pending, async () => {
      const moved = await hub.api.moveInstance(req, signal);
      after?.(moved.record);
      hub.upsertInstance(moved.record);
      await refreshPages();
      return { value: moved.record, toast: { tone: 'ok', message: msg } };
    });
  };
  if (inst.instance.surface === 'page' && inst.instance.placement.page_slug) {
    const pslug = inst.instance.placement.page_slug;
    const pinned = inst.instance.placement.page_nav === 'primary';
    if (!onPromotedPage) {
      out.push(mkButton(doc, 'Open page', {
        variant: 'secondary',
        action: 'host-open-page',
        onAction: async () => { await refreshPages(); navigate({ view: pslug }); },
      }));
    }
    const nextNav: PageNavMode = pinned ? 'none' : 'primary';
    out.push(mkButton(doc, pinned ? 'Unpin nav' : 'Pin to nav', {
      variant: 'ghost',
      action: 'host-toggle-page-nav',
      disabled: offline,
      onAction: () => runMove(
        `nav:${inst.instance.id}`,
        `${nextNav === 'primary' ? 'Pinning' : 'Unpinning'} ${pslug}\u2026`,
        { instance_id: inst.instance.id, expected_version: inst.node_version, surface: 'page', page_slug: pslug, page_nav: nextNav },
        nextNav === 'primary' ? `Pinned ${pslug} to primary nav` : `Unpinned ${pslug} from primary nav`,
      ),
    }));
    const sup = cls?.class.supported_surfaces;
    const demoteSurf: ViewSurface = !sup?.length || sup.includes('grid')
      ? 'grid'
      : (sup.find((s) => s !== 'page') ?? 'grid');
    out.push(mkButton(doc, 'Demote page', {
      variant: 'ghost',
      action: 'host-demote-page',
      disabled: offline,
      onAction: () => runMove(
        `demote:${inst.instance.id}`,
        `Demoting ${pslug}\u2026`,
        { instance_id: inst.instance.id, expected_version: inst.node_version, surface: demoteSurf },
        `Demoted ${pslug} to ${demoteSurf === 'grid' ? 'dashboard' : demoteSurf}`,
        () => { if (onPromotedPage) navigate({ view: 'views', tab: 'dashboard', view_id: inst.instance.id }, true); },
      ),
    }));
  } else if (
    !inst.instance.detached_snapshot &&
    (!cls || ((cls.class.lifecycle === 'active' || cls.class.lifecycle === 'deprecated') && cls.class.supported_surfaces.includes('page')))
  ) {
    const slug = defaultPageSlugForClass(cls?.class.slug ?? inst.instance.class_id.replace(/^vc_/, ''));
    out.push(mkButton(doc, 'Promote to page', {
      variant: 'secondary',
      action: 'host-promote-page',
      disabled: offline,
      onAction: () => runMove(
        `promote:${inst.instance.id}`,
        `Promoting to ${slug}\u2026`,
        { instance_id: inst.instance.id, expected_version: inst.node_version, surface: 'page', page_slug: slug, page_nav: 'none' },
        `Promoted to ?view=${slug}`,
      ),
    }));
  }
  return out;
}

const instBusy = new WeakMap<ViewsHub, Set<string>>();
const mkInstRunner = (doc: Document, hub: ViewsHub, sig: AbortSignal) =>
  createViewsActionRunner(doc, sig, { isOffline: hub.isOffline, onConflict: () => { void hub.refresh({ force: true }); } });

async function setInstLifecycle(
  doc: Document,
  hub: ViewsHub,
  rec: ViewInstanceRecord,
  label: string,
  sig: AbortSignal,
  restore: boolean,
  onSoftClosed?: (closed: ViewInstanceRecord) => void,
  onManifestDirty?: () => Promise<void> | void,
): Promise<ViewInstanceRecord | null> {
  const effSig = restore && sig.aborted ? AbortSignal.timeout(15_000) : sig;
  if (effSig.aborted) return null;
  const runner = mkInstRunner(doc, hub, effSig);
  if (hub.isOffline()) { runner.warnOffline(); return null; }
  const id = rec.instance.id;
  let set = instBusy.get(hub);
  if (!set) instBusy.set(hub, (set = new Set()));
  if (set.has(id)) return null;
  set.add(id);
  const ov = hub.overlayInstance(id, (cur) => {
    const b = cur ?? (restore ? rec : null);
    return b ? { ...b, instance: { ...b.instance, lifecycle: restore ? 'active' : 'soft_closed' } } : null;
  });
  try {
    return await runner.run(id, `${restore ? 'Restoring' : 'Removing'} ${label}\u2026`, async () => {
      const r = (await hub.api.deleteInstance({
        instance_id: id,
        expected_version: rec.node_version,
        ...(restore ? { restore: true } : { undoable_ttl_ms: DEFAULT_SOFT_CLOSE_TTL_MS }),
      }, effSig)).record;
      ov.commit(r);
      if (restore) {
        if (r.instance.surface === 'page') await onManifestDirty?.();
        return { value: r, toast: { tone: 'ok', message: `Restored ${label}` } };
      }
      if (rec.instance.surface === 'page') void onManifestDirty?.();
      onSoftClosed?.(r);
      const undo = async (): Promise<void> => { await restoreInstance(doc, hub, r, label, sig, onManifestDirty); };
      defaultUndoStack.push({ id: mintClientOpId(), commandId: 'views.instance.delete', label: `Remove ${label}`, timestamp: Date.now(), source: 'pointer', undo });
      return { value: r, toast: { tone: 'neutral', message: `Removed ${label} (class & shared data kept)`, durationMs: 10_000, undo, undoLabel: 'Undo' } };
    }, () => ov.rollback());
  } finally {
    set.delete(id);
  }
}

export const restoreInstance = (
  doc: Document,
  hub: ViewsHub,
  rec: ViewInstanceRecord,
  label: string,
  sig: AbortSignal,
  onManifestDirty?: () => Promise<void> | void,
): Promise<ViewInstanceRecord | null> =>
  setInstLifecycle(doc, hub, rec, label, sig, true, undefined, onManifestDirty);

export const softCloseInstance = (
  doc: Document,
  hub: ViewsHub,
  rec: ViewInstanceRecord,
  label: string,
  sig: AbortSignal,
  onSoftClosed?: (closed: ViewInstanceRecord) => void,
  onManifestDirty?: () => Promise<void> | void,
): Promise<ViewInstanceRecord | null> =>
  setInstLifecycle(doc, hub, rec, label, sig, false, onSoftClosed, onManifestDirty);

/** Opens the 3-phase View Class deletion dialog (impact plan -> policy select -> <imp-confirm-gate>). */
export function openDeleteClassDialog(opts: {
  readonly doc: Document;
  readonly hub: ViewsHub;
  readonly signal: AbortSignal;
  readonly target: ViewClassRecord;
  readonly onDeleted?: (classId: string) => void;
}): void {
  const { doc, hub, target } = opts;
  const cls = target.class;
  const modal = mountModal(doc, opts.signal, {
    title: `Delete class · ${cls.title}`,
    description: 'Review live instances and owned artifacts, pick explicit policies, then confirm. Shared Store data is never deleted.',
    part: 'views-delete-dialog',
    size: 'lg',
  });

  let instancePolicy: InstanceDeletionPolicy = 'block_if_active';
  let dataPolicy: DataDeletionPolicy = 'retain';
  let plan: ClassDeletionPlan | null = null;
  let planLoading = false;
  let planGen = 0;

  const offNote = doc.createElement('imp-callout');
  offNote.setAttribute('tone', 'warn');
  offNote.setAttribute('title', `Offline (${ERR_OFFLINE_ONE_WAY})`);
  offNote.dataset['part'] = 'delete-offline-note';
  offNote.textContent = 'Deleting a View Class is a one-way action and is blocked while offline. Reconnect to delete.';
  offNote.hidden = true;

  const instSel = mkSelect(doc, 'Instance policy', 'delete-instance-policy', (v) => {
    instancePolicy = v as InstanceDeletionPolicy;
    void loadPlan();
  });
  syncSelect(instSel, INSTANCE_POLICY_OPTS, instancePolicy);

  const dataSel = mkSelect(doc, 'Data policy', 'delete-data-policy', (v) => {
    dataPolicy = v as DataDeletionPolicy;
    void loadPlan();
  });
  syncSelect(dataSel, DATA_POLICY_OPTS, dataPolicy);

  const polGrid = el(doc, 'div', 'vw-form-grid');
  polGrid.append(
    mkLabeled(doc, 'Instance policy', instSel, 'How to handle live or pinned instances.'),
    mkLabeled(doc, 'Owned data policy', dataSel, 'Applies strictly to view-owned artifacts.'),
  );

  const includeOthersCb = mkCheckbox(doc, 'Include pinned instances owned by other principals (admin)', 'delete-include-others', false);
  includeOthersCb.hidden = true;

  const impactBox = el(doc, 'div', 'vw-impact');
  impactBox.dataset['part'] = 'delete-impact';

  const blockNote = doc.createElement('imp-callout');
  blockNote.setAttribute('tone', 'warn');
  blockNote.dataset['part'] = 'delete-blocked-note';
  const blockText = el(doc, 'span');
  blockNote.appendChild(blockText);
  blockNote.hidden = true;

  const errEl = mkErrorLine(doc, 'delete-error');

  const gate = doc.createElement('imp-confirm-gate') as ImpConfirmGate;
  gate.variant = 'inline';
  gate.tone = 'danger';
  gate.reversibility = 'one-way';
  gate.requireTrusted = true;
  gate.dataset['part'] = 'delete-confirm-gate';
  gate.hidden = true;
  gate.addEventListener('imp-close', (e) => e.stopPropagation(), { signal: modal.ac.signal });
  gate.onCancel = () => modal.close();
  const delToasts = createWorkingToasts(doc, modal.ac.signal);
  gate.onConfirm = async () => {
    if (hub.isOffline()) throw offlineOneWayError('view_class_delete');
    if (!plan) throw new Error('Impact plan is not loaded yet.');
    const cur = plan;
    let wt = delToasts.open(dataPolicy === 'trash_then_purge' ? `Moving ${cls.slug} to trash\u2026` : `Deleting ${cls.slug}\u2026`);
    try {
      const resp = await hub.api.deleteClass({
        class_id: cls.id,
        plan_hash: cur.plan_hash,
        instance_policy: instancePolicy,
        data_policy: dataPolicy,
        expected_version: cur.node_version,
        ...(dataPolicy === 'purge_now' ? { confirm_slug: gate.matchValue } : {}),
        ...(instancePolicy === 'cascade_remove' && includeOthersCb.checked ? { include_other_principals: true } : {}),
      }, modal.ac.signal);
      delToasts.settle(wt, {
        tone: 'ok',
        message: resp.lifecycle === 'trashed' ? `Moved ${cls.slug} to trash` : `Deleted ${cls.slug}`,
      });
      wt = null;
      await hub.refresh({ force: true });
      modal.close();
      opts.onDeleted?.(cls.id);
    } catch (err) {
      if (modal.ac.signal.aborted || isAbortError(err) || viewErrorStatus(err) === 401) {
        delToasts.dismiss(wt);
      } else {
        const conflict = isViewConflictError(err);
        delToasts.settle(wt, { tone: conflict ? 'warn' : 'danger', message: formatErrorMessage(err), durationMs: 5000 });
      }
      if (parseViewErrorCode(err) === ERR_PLAN_STALE) {
        void loadPlan();
      }
      throw err;
    }
  };

  const refreshPlanBtn = mkButton(doc, 'Refresh plan', {
    variant: 'ghost',
    size: 'md',
    icon: 'refresh-cw',
    action: 'refresh-delete-plan',
    onAction: () => { void loadPlan(); },
  });
  const closeBtn = mkButton(doc, 'Close', { size: 'md', action: 'cancel-delete', onAction: modal.close });
  modal.actions.append(refreshPlanBtn, closeBtn);
  modal.body.append(offNote, polGrid, includeOthersCb, impactBox, blockNote, errEl, gate);

  const renderImpact = (): void => {
    const offline = hub.isOffline();
    offNote.hidden = !offline;
    setBoolAttr(refreshPlanBtn, 'disabled', offline || planLoading);
    if (planLoading && !plan) {
      syncChildren(impactBox, [el(doc, 'p', 'vw-muted', 'Computing deletion impact plan…')]);
      gate.hidden = true;
      gate.open = false;
      return;
    }
    if (!plan) {
      syncChildren(impactBox, [
        el(doc, 'p', 'vw-muted', offline ? `Impact plan unavailable offline (${ERR_OFFLINE_ONE_WAY}).` : 'No impact plan loaded.'),
      ]);
      gate.hidden = true;
      gate.open = false;
      return;
    }
    const od = plan.owned_data_summary;
    const totalOwned = od.view_records + od.view_annotations + od.view_saved_filters + od.view_rollups;
    const dl = el(doc, 'dl', 'vw-kv');
    const addKv = (k: string, v: string, mono = false): void => {
      dl.appendChild(el(doc, 'dt', undefined, k));
      dl.appendChild(el(doc, 'dd', mono ? 'vw-mono' : undefined, v));
    };
    addKv('Live instances', formatCount(plan.live_instances.length), true);
    addKv('Owned records', `${formatCount(totalOwned)} (${formatCount(od.view_revisions)} rev, ${formatBytes(od.estimated_bytes)})`, true);
    addKv('Owned triggers', formatCount(plan.owned_triggers.length), true);
    addKv('Disk mirror', od.disk_mirror_path ?? 'None', Boolean(od.disk_mirror_path));
    addKv('Owned Markdown', od.markdown_paths.length ? od.markdown_paths.join(', ') : 'None');
    addKv(
      'Shared reads (untouched)',
      plan.shared_reads_untouched.length ? plan.shared_reads_untouched.map(formatSharedSource).join(', ') : 'None declared',
    );
    addKv('Surfaces removed', plan.registered_surfaces.length ? plan.registered_surfaces.join(', ') : 'None');
    addKv('Plan hash', plan.plan_hash.slice(0, 16), true);

    const nodes: Node[] = [dl];
    if (plan.live_instances.length) {
      const list = el(doc, 'ul', 'vw-impact-list');
      for (const li of plan.live_instances) {
        const item = el(doc, 'li', 'vw-impact-item');
        item.append(
          el(doc, 'span', 'vw-mono', li.id),
          mkBadge(doc, li.surface, 'neutral', 'outline'),
          mkBadge(doc, li.workspace_scope, 'neutral', 'outline'),
          el(doc, 'span', 'vw-muted', li.owner),
        );
        if (li.pinned) item.appendChild(mkBadge(doc, 'pinned', 'warn'));
        list.appendChild(item);
      }
      nodes.push(list);
    }
    syncChildren(impactBox, nodes);

    const hasOtherPinned = plan.live_instances.some((i) => i.pinned && i.owner !== target.owner);
    includeOthersCb.hidden = !(instancePolicy === 'cascade_remove' && hasOtherPinned);

    const blockedByUse = instancePolicy === 'block_if_active' && plan.live_instances.length > 0;
    if (blockedByUse) {
      blockNote.title = `Blocked (${ERR_VIEW_CLASS_IN_USE})`;
      setText(blockText, `${plan.live_instances.length} live instance(s) reference this class. Choose 'Detach read-only snapshot' or 'Cascade remove instances' to proceed.`);
      blockNote.hidden = false;
    } else {
      blockNote.hidden = true;
    }

    if (blockedByUse || planLoading) {
      gate.open = false;
      gate.hidden = true;
      return;
    }

    gate.hidden = false;
    gate.title = plan.confirm.title;
    gate.description = `${plan.confirm.summary} ${plan.confirm.blast_radius}`.trim();
    gate.confirmLabel = plan.confirm.confirm_label || 'Delete class';
    gate.cancelLabel = plan.confirm.cancel_label || 'Cancel';
    gate.tone = plan.confirm.tone === 'warn' ? 'warn' : 'danger';
    gate.requireMatch = plan.confirm.require_match ?? (dataPolicy === 'purge_now' ? cls.slug : '');
    gate.dataset['offline'] = offline ? 'true' : 'false';
    if (!gate.open) gate.open = true;
  };

  const loadPlan = async (): Promise<void> => {
    const gen = ++planGen;
    showErr(errEl, null);
    if (hub.isOffline()) {
      planLoading = false;
      renderImpact();
      return;
    }
    planLoading = true;
    renderImpact();
    try {
      const next = await hub.api.deletePlan({
        class_id: cls.id,
        instance_policy: instancePolicy,
        data_policy: dataPolicy,
      }, modal.ac.signal);
      if (gen !== planGen || modal.ac.signal.aborted) return;
      plan = next;
    } catch (err) {
      if (gen !== planGen || isAbortError(err)) return;
      showErr(errEl, formatErrorMessage(err));
    } finally {
      if (gen === planGen) {
        planLoading = false;
        renderImpact();
      }
    }
  };

  const stopOff = effect(() => {
    void hub.snapshot.value.offline;
    renderImpact();
  });
  modal.ac.signal.addEventListener('abort', stopOff, { once: true });
  void loadPlan();
}
