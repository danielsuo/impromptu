// packages/views/ui/views_dialogs.ts — Lifecycle dialogs for Views: create/edit class (with
// capability-widening <imp-confirm-gate>), fork class, per-tier move/resize, and 3-phase
// <imp-confirm-gate>-guarded class deletion with upfront impact preview.

import { defineCheckbox } from '@imp/components/checkbox';
import { type ImpConfirmGate, defineConfirmGate } from '@imp/components/confirm_gate';
import type { ImpDialog } from '@imp/components/dialog';
import '@imp/components/dialog';
import type { ImpSelect, SelectOption } from '@imp/components/select';
import { defineTextarea } from '@imp/components/textarea';
import { createWorkingToasts, toast } from '@imp/components/toast';
import { mintClientOpId } from '@imp/core/dispatch';
import { defaultUndoStack } from '@imp/core/doors';
import { hasOpenOverlay } from '@imp/core/focus';
import { formatBytes, formatCount } from '@imp/core/format';
import { isProtoKey } from '@imp/core/mount';
import { effect } from '@imp/core/reactive';
import { type ViewsHub, offlineOneWayError } from './views_api.js';
import {
  createViewsActionRunner,
  el,
  ensureViewsComponents,
  getObMaps,
  mkBadge,
  mkButton,
  mkCheckbox,
  mkDetails,
  mkInput,
  mkLabeled,
  mkSelect,
  mkTextarea,
  queueViewsOp,
  setBoolAttr,
  setText,
  syncChildren,
  syncSelect,
  watchViewsOp,
} from './views_dom.js';
import {
  DEFAULT_SOFT_CLOSE_TTL_MS,
  ERR_OFFLINE_ONE_WAY,
  ERR_PLAN_STALE,
  ERR_TAINT_BLOCKED,
  ERR_VIEW_CLASS_IN_USE,
  MAX_DASHBOARD_COLS,
  MAX_DASHBOARD_ROWS,
  MAX_VIEW_SOURCES,
  VIEW_PARADIGMS,
  VIEW_PROMPT_PLACEHOLDER,
  VIEW_SURFACES,
  buildOpenPageIntent,
  buildResizeMove,
  buildViewClassRequest,
  checkViewSourcesLimit,
  configurablePageParams,
  countViewSources,
  defaultPageSlugForClass,
  describeMirrorState,
  describeNavBadge,
  describeOriginBadge,
  filterDashboardInstances,
  formatErrorMessage,
  formatParamValue,
  formatSharedSource,
  formatCrossAppImpact,
  isAbortError,
  isClassInstantiable,
  isClassTainted,
  isLiveInstance,
  isValidPageSlug,
  isValidSlug,
  isViewConflictError,
  isViewPromptSubmitKey,
  parseJsonObject,
  parseParamInput,
  parseViewErrorCode,
  resolveTierPlacement,
  starterSpecForParadigm,
  viewErrorStatus,
  viewsTempId,
} from './views_model.js';
import type {
  ClassDeletionPlan,
  DataDeletionPolicy,
  InstanceDeletionPolicy,
  JsonObject,
  JsonValue,
  PageNavMode,
  SizeSlot,
  ViewClassBody,
  ViewClassGetResp,
  ViewClassRecord,
  ViewClassSaveReq,
  ViewInstanceMoveReq,
  ViewInstanceRecord,
  ViewPageSpec,
  ViewParadigm,
  ViewSurface,
  ViewportTier,
  ViewsNavHost,
} from './views_types.js';

const PARADIGM_OPTS: readonly SelectOption[] = VIEW_PARADIGMS.map((p) => ({ value: p, label: p }));
const SIZE_OPTS: readonly SelectOption[] = [{ value: 'sm', label: 'Small (1)' }, { value: 'md', label: 'Medium (2)' }, { value: 'lg', label: 'Large (4)' }];
const INSTANCE_POLICY_OPTS: readonly SelectOption[] = [
  { value: 'block_if_active', label: 'Block if active' }, { value: 'detach_snapshot', label: 'Detach snapshot' }, { value: 'cascade_remove', label: 'Cascade remove' },
];
const DATA_POLICY_OPTS: readonly SelectOption[] = [
  { value: 'retain', label: 'Retain data' }, { value: 'trash_then_purge', label: 'Trash (7d)' },
  { value: 'export_then_purge', label: 'Export + trash' }, { value: 'purge_now', label: 'Purge now (slug)' },
];
const SURFACE_OPTS: readonly SelectOption[] = VIEW_SURFACES.map((s) => ({ value: s, label: s }));
const spanOpts = (max: number, u: string): SelectOption[] => Array.from({ length: max }, (_, i) => ({ value: String(i + 1), label: `${i + 1} ${u}` }));
const setBusy = (btn: Element, on: boolean): void => { setBoolAttr(btn, 'loading', on); setBoolAttr(btn, 'disabled', on); };
const addKvRow = (doc: Document, dl: HTMLElement, k: string, v: string, mono = false): void =>
  dl.append(el(doc, 'dt', undefined, k), el(doc, 'dd', mono ? 'vw-mono' : undefined, v));

function mountModal(
  doc: Document,
  parentSignal: AbortSignal,
  opts: { readonly title: string; readonly description: string; readonly part: string; readonly size?: 'sm' | 'md' | 'lg'; readonly returnFocus?: HTMLElement | null },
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
    for (const s of dlg.querySelectorAll?.<ImpSelect>('imp-select[open]') ?? []) s.open = false;
    if (dlg.open) dlg.open = false;
    dlg.remove();
    const rf = dlg.dataset['replacing'] ? null : opts.returnFocus;
    if (!parentSignal.aborted && rf?.isConnected && !rf.hidden && !rf.hasAttribute('disabled') && !rf.closest?.('[hidden], [inert]') && !hasOpenOverlay(doc)) {
      const ae = doc.activeElement;
      if (ae !== rf && !rf.contains(ae)) rf.focus({ preventScroll: true });
    }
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

export interface ClassEditorDialogOpts {
  readonly doc: Document;
  readonly hub: ViewsHub;
  readonly signal: AbortSignal;
  readonly existing?: ViewClassRecord;
  readonly workbenchId?: string;
  readonly getChannel?: () => string | undefined;
  readonly getSourceView?: () => string | undefined;
  readonly initialPrompt?: string;
  readonly initialError?: string;
  readonly returnFocus?: HTMLElement | null;
  readonly onSaved?: (rec: ViewClassRecord) => void;
  readonly onRequested?: (messageId?: string) => void;
}

export function openClassEditorDialog(opts: ClassEditorDialogOpts): void {
  const { doc, hub, existing } = opts;
  if (!existing) {
    const open = doc.querySelector?.<HTMLElement>('[data-part="views-editor-dialog"][open]');
    if (open) {
      (open.querySelector?.<HTMLElement>('textarea, input') ?? open).focus({ preventScroll: true });
      return;
    }
  }
  const cls = existing?.class;
  const modal = mountModal(doc, opts.signal, {
    title: cls ? `Edit ${cls.title}` : 'New View',
    description: cls ? `Save a revision of ${cls.slug} (v${cls.class_version}, LKG v${cls.lkg_version}).` : '',
    part: 'views-editor-dialog',
    size: cls ? 'lg' : 'md',
    ...(opts.returnFocus && { returnFocus: opts.returnFocus }),
  });
  let paradigm: ViewParadigm = cls?.paradigm ?? 'imp.view@1', sizeSlot: SizeSlot = cls?.default_size_slot ?? 'md', specTouched = Boolean(cls);
  const slugInp = mkInput(doc, { label: 'Slug', part: 'class-slug', value: cls?.slug ?? '', placeholder: 'task-pulse', disabled: Boolean(cls), spellcheck: false });
  const titleInp = mkInput(doc, { label: 'Title', part: 'class-title', value: cls?.title ?? '', placeholder: 'Task Pulse' });
  const descInp = mkInput(doc, { label: 'Description', part: 'class-description', value: cls?.description ?? '' });
  const summaryInp = mkInput(doc, { label: 'Revision summary', part: 'class-summary' });
  const specTa = mkTextarea(doc, {
    label: 'Spec JSON', part: 'class-spec', rows: 8,
    value: JSON.stringify(cls ? cls.spec : starterSpecForParadigm(paradigm, 'my-view', 'My View'), null, 2),
  });
  specTa.addEventListener('imp-input', () => { specTouched = true; }, { signal: modal.ac.signal });
  const parSel = mkSelect(doc, 'Paradigm', 'class-paradigm', (val) => {
    paradigm = val as ViewParadigm;
    if (!specTouched && !cls) specTa.value = JSON.stringify(starterSpecForParadigm(paradigm, slugInp.value, titleInp.value), null, 2);
  });
  syncSelect(parSel, PARADIGM_OPTS, paradigm);
  const sizeSel = mkSelect(doc, 'Default size', 'class-size-slot', (val) => { sizeSlot = val as SizeSlot; });
  syncSelect(sizeSel, SIZE_OPTS, sizeSlot);
  const grid2 = (...kids: HTMLElement[]): HTMLDivElement => { const d = el(doc, 'div', 'vw-form-grid'); d.append(...kids); return d; };
  const manualFields = [
    grid2(mkLabeled(doc, 'Slug', slugInp), mkLabeled(doc, 'Title', titleInp)),
    grid2(mkLabeled(doc, 'Paradigm', parSel), mkLabeled(doc, 'Default size', sizeSel)),
    mkLabeled(doc, 'Description', descInp),
    mkLabeled(doc, 'Spec JSON', specTa),
    mkLabeled(doc, 'Revision summary', summaryInp),
  ];
  const errEl = mkErrorLine(doc);
  if (opts.initialError) showErr(errEl, opts.initialError);
  const widenGate = doc.createElement('imp-confirm-gate') as ImpConfirmGate;
  Object.assign(widenGate, { variant: 'inline', tone: 'warn', reversibility: 'one-way', requireTrusted: true, hidden: true });
  widenGate.dataset['part'] = 'widening-confirm-gate';
  widenGate.addEventListener('imp-close', (e) => e.stopPropagation(), { signal: modal.ac.signal });

  let busy = false;
  let syncReq = (): void => {};
  const saveBtn = mkButton(doc, cls ? 'Save revision' : 'Save spec', {
    variant: cls ? 'primary' : 'secondary',
    size: 'md',
    action: 'save-class',
    onAction: () => { void submit(false, existing?.node_version); },
  });
  const cancelBtn = mkButton(doc, 'Cancel', { size: 'md', action: 'cancel-dialog', onAction: modal.close });
  const sig = { signal: modal.ac.signal };

  if (cls) {
    modal.body.append(...manualFields, errEl, widenGate);
    modal.actions.append(cancelBtn, saveBtn);
  } else {
    const promptTa = mkTextarea(doc, {
      label: 'Describe the view you want',
      part: 'class-prompt',
      rows: 5,
      value: opts.initialPrompt ?? hub.getCreateDraft(),
      placeholder: VIEW_PROMPT_PLACEHOLDER,
    });
    promptTa.setAttribute('spellcheck', 'true');
    const adv = el(doc, 'details', 'vw-details');
    adv.dataset['part'] = 'class-advanced';
    const advSum = el(doc, 'summary', undefined, 'Advanced');
    advSum.dataset['action'] = 'toggle-advanced';
    const advBody = el(doc, 'div', 'vw-stack');
    advBody.append(...manualFields);
    adv.append(advSum, advBody);
    advBody.hidden = saveBtn.hidden = true;
    adv.addEventListener('toggle', () => { advBody.hidden = saveBtn.hidden = !adv.open; }, sig);

    const toasts = createWorkingToasts(doc, opts.signal);
    const submitPrompt = async (): Promise<void> => {
      if (busy || opts.signal.aborted) return;
      const raw = promptTa.value;
      const built = buildViewClassRequest({
        prompt: raw, name: titleInp.value, slug: slugInp.value,
        ...(opts.workbenchId !== undefined && { workbenchId: opts.workbenchId }),
      });
      if (!built) { syncReq(); return; }
      if (hub.isOffline()) {
        const hint = 'Reconnect to send your view request.';
        showErr(errEl, `Unavailable offline. ${hint}`);
        toasts.emit({ tone: 'warn', title: 'Unavailable offline', description: hint, durationMs: 3000 });
        return;
      }
      busy = true;
      const ep = hub.scopeEpoch(), ch = opts.getChannel?.(), sv = opts.getSourceView?.();
      hub.setCreateDraft('');
      modal.close();
      const wt = toasts.open('Sending view request\u2026', built.titleHint);
      try {
        const res = await hub.api.requestClass({ body: built.body, ...(ch && { channel: ch }), ...(sv !== undefined && { source_view: sv }) }, opts.signal);
        if (opts.signal.aborted || hub.scopeEpoch() !== ep) { toasts.dismiss(wt); return; }
        toasts.settle(wt, {
          tone: 'ok', title: 'View request sent', durationMs: 4000,
          description: built.titleHint ? `Requested ${built.titleHint}.` : 'The agent will build and save it.',
        });
        opts.onRequested?.(res.message?.id);
      } catch (err) {
        const same = hub.scopeEpoch() === ep;
        if (viewErrorStatus(err) === 401) { if (same) hub.setCreateDraft(''); toasts.dismiss(wt); return; }
        if (same && !hub.getCreateDraft()) hub.setCreateDraft(raw);
        if (opts.signal.aborted || isAbortError(err) || !same) { toasts.dismiss(wt); return; }
        const detail = formatErrorMessage(err);
        toasts.settle(wt, {
          tone: isViewConflictError(err) ? 'warn' : 'danger',
          title: 'Could not send view request',
          description: detail,
          durationMs: 8000,
          action: {
            label: 'Reopen',
            onAction: () => {
              if (!opts.signal.aborted && hub.scopeEpoch() === ep && !doc.querySelector('[data-part="views-editor-dialog"]')) {
                openClassEditorDialog({ ...opts, initialPrompt: raw, initialError: detail });
              }
            },
          },
        });
      }
    };

    const reqBtn = mkButton(doc, 'Create', {
      variant: 'primary', size: 'md', action: 'request-class',
      onAction: () => { void submitPrompt(); },
    });
    syncReq = () => setBoolAttr(reqBtn, 'disabled', busy || !promptTa.value.trim());
    const onPrompt = (): void => {
      hub.setCreateDraft(promptTa.value);
      if (!errEl.hidden) showErr(errEl, null);
      syncReq();
    };
    promptTa.addEventListener('imp-input', onPrompt, sig);
    promptTa.addEventListener('imp-change', onPrompt, sig);
    promptTa.addEventListener('keydown', (ev) => {
      if (!isViewPromptSubmitKey(ev, promptTa.composing)) return;
      ev.preventDefault(); ev.stopPropagation();
      void submitPrompt();
    }, sig);
    syncReq();
    modal.body.append(promptTa, adv, errEl, widenGate);
    modal.actions.append(cancelBtn, saveBtn, reqBtn);
    promptTa.focus({ preventScroll: true });
  }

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
    busy = true; setBusy(saveBtn, true); syncReq();
    try {
      const resp = await hub.api.saveClass(req, modal.ac.signal);
      hub.upsertClass(resp.record);
      const done = (rec: ViewClassRecord, message: string): void => {
        void hub.refresh({ force: true }); toast({ document: doc, tone: 'ok', message }); modal.close(); opts.onSaved?.(rec);
      };
      if (resp.staged_for_approval && !approveWidening) {
        const w = (resp.widened_capabilities ?? []).join(', ') || 'capabilities';
        Object.assign(widenGate, {
          hidden: false, title: 'Approve widened capabilities', confirmLabel: 'Approve & apply',
          description: `Widens: ${w}. Instances stay on LKG v${resp.record.class.lkg_version} until approved.`,
          onCancel: () => { widenGate.hidden = true; modal.close(); },
          onConfirm: async () => {
            const sv = resp.record.class.staged_version;
            if (sv === undefined) { await submit(true, resp.record.node_version); return; }
            if (hub.isOffline()) throw offlineOneWayError('view_class_approve_staged');
            const ap = await hub.api.approveStagedClass({ class_id: resp.record.class.id, staged_version: sv, expected_version: resp.record.node_version }, modal.ac.signal);
            hub.upsertClass(ap.record);
            done(ap.record, `Approved ${ap.record.class.title} v${ap.applied_version}`);
          },
        });
        widenGate.open = true;
        return;
      }
      done(resp.record, resp.created ? `Created ${resp.record.class.title}` : `Saved ${resp.record.class.title} v${resp.record.class.class_version}`);
    } catch (err) {
      if (isAbortError(err)) return;
      if (approveWidening) throw err;
      showErr(errEl, formatErrorMessage(err));
    } finally { busy = false; setBusy(saveBtn, false); syncReq(); }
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
    title: `Fork ${source.class.title}`, description: `Create a v1 view from ${source.class.slug}.`, part: 'views-fork-dialog', size: 'sm',
  });
  const slugInp = mkInput(doc, { label: 'New slug', part: 'fork-slug', value: `${source.class.slug.slice(0, 42)}-fork`, spellcheck: false });
  const titleInp = mkInput(doc, { label: 'New title', part: 'fork-title', value: `${source.class.title} (Fork)` });
  const rebindCb = instance ? mkCheckbox(doc, 'Rebind instance to fork', 'fork-rebind', true) : null;
  const errEl = mkErrorLine(doc);
  modal.body.append(mkLabeled(doc, 'New slug', slugInp), mkLabeled(doc, 'Title', titleInp), ...(rebindCb ? [rebindCb] : []), errEl);
  const forkBtn = mkButton(doc, 'Fork view', {
    variant: 'primary', size: 'md', action: 'confirm-fork',
    onAction: async () => {
      showErr(errEl, null);
      const newSlug = slugInp.value.trim();
      if (!isValidSlug(newSlug)) { showErr(errEl, 'Slug must match [a-z][a-z0-9_-]{0,47}.'); return; }
      setBusy(forkBtn, true);
      try {
        const resp = await hub.api.forkClass({
          source_class_id: source.class.id, new_slug: newSlug,
          ...(titleInp.value.trim() && { title: titleInp.value.trim() }),
          ...(instance && rebindCb?.checked && { rebind_instance_id: instance.instance.id, rebind_expected_version: instance.node_version }),
        }, modal.ac.signal);
        hub.upsertClass(resp.record);
        if (resp.rebound_instance) hub.upsertInstance(resp.rebound_instance);
        void hub.refresh({ force: true });
        toast({ document: doc, tone: 'ok', message: `Forked to ${resp.record.class.slug}` });
        modal.close();
        opts.onForked?.(resp.record, resp.rebound_instance);
      } catch (err) { if (!isAbortError(err)) showErr(errEl, formatErrorMessage(err)); }
      finally { setBusy(forkBtn, false); }
    },
  });
  modal.actions.append(mkButton(doc, 'Cancel', { size: 'md', onAction: modal.close }), forkBtn);
}

export function openMoveInstanceDialog(opts: {
  readonly doc: Document; readonly hub: ViewsHub; readonly signal: AbortSignal; readonly instance: ViewInstanceRecord;
  readonly title: string; readonly tier: ViewportTier; readonly onDuplicate?: () => void; readonly onMoved?: (rec: ViewInstanceRecord) => void;
}): void {
  const { doc, hub, instance, tier } = opts;
  const eff = resolveTierPlacement(instance.instance.placement, tier);
  const modal = mountModal(doc, opts.signal, {
    title: `Move & resize · ${opts.title}`, description: `Saves to '${tier}' tier only.`, part: 'views-move-dialog', size: 'sm',
  });
  let surface: ViewSurface = instance.instance.surface;
  let colSpan = Math.min(MAX_DASHBOARD_COLS, eff.grid.col_span), rowSpan = Math.min(MAX_DASHBOARD_ROWS, eff.grid.row_span);
  const ownerCls = hub.snapshot.peek().classes.find((c) => c.class.id === instance.instance.class_id);
  const fallbackSlug = defaultPageSlugForClass(ownerCls?.class.slug ?? instance.instance.class_id.replace(/^vc_/, ''));
  let pageNav: PageNavMode = instance.instance.placement.page_nav ?? 'none';
  const pageSlugInp = mkInput(doc, { label: 'Page slug', part: 'move-page-slug', value: instance.instance.placement.page_slug ?? fallbackSlug, placeholder: fallbackSlug, spellcheck: false });
  const pageNavSel = mkSelect(doc, 'Navigation', 'move-page-nav', (v) => { pageNav = v === 'primary' ? 'primary' : 'none'; });
  syncSelect(pageNavSel, [{ value: 'none', label: 'Omnibox / URL only' }, { value: 'primary', label: 'Pin to primary nav' }], pageNav);
  const pageBox = el(doc, 'div', 'vw-form-grid');
  pageBox.dataset['part'] = 'move-page-options';
  pageBox.append(mkLabeled(doc, 'Page route (?view=)', pageSlugInp), mkLabeled(doc, 'Navigation', pageNavSel));
  pageBox.hidden = surface !== 'page';
  const sup = ownerCls?.class.supported_surfaces;
  const surfs = (sup?.length ? SURFACE_OPTS.filter((o) => sup.includes(o.value as ViewSurface)) : SURFACE_OPTS)
    .filter((o) => !instance.instance.detached_snapshot || o.value !== 'page');
  const surfSel = mkSelect(doc, 'Surface', 'move-surface', (v) => { surface = v as ViewSurface; pageBox.hidden = surface !== 'page'; });
  syncSelect(surfSel, surfs, surface);
  const colSel = mkSelect(doc, 'Columns', 'move-col-span', (v) => { colSpan = Number(v) || 1; });
  syncSelect(colSel, spanOpts(MAX_DASHBOARD_COLS, 'col'), String(colSpan));
  const rowSel = mkSelect(doc, 'Rows', 'move-row-span', (v) => { rowSpan = Number(v) || 1; });
  syncSelect(rowSel, spanOpts(MAX_DASHBOARD_ROWS, 'row'), String(rowSpan));
  const gridRow = el(doc, 'div', 'vw-form-grid');
  gridRow.append(mkLabeled(doc, `Width (${tier})`, colSel), mkLabeled(doc, `Height (${tier})`, rowSel));
  const errEl = mkErrorLine(doc);
  const extra = el(doc, 'div', 'vw-row-actions');
  if (opts.onDuplicate) extra.appendChild(mkButton(doc, 'Duplicate', { action: 'duplicate-instance', onAction: () => { modal.close(); opts.onDuplicate?.(); } }));
  const latest = async (): Promise<ViewInstanceRecord> => {
    await hub.waitInstance(instance.instance.id);
    const rid = hub.resolveInstanceId(instance.instance.id);
    return hub.snapshot.peek().instances.find((r) => r.instance.id === rid || r.instance.id === instance.instance.id) ?? instance;
  };
  if (eff.hasTierOverride) {
    extra.appendChild(mkButton(doc, `Reset ${tier}`, {
      variant: 'ghost', action: 'reset-tier',
      onAction: async () => {
        try {
          const cur = await latest();
          if (modal.ac.signal.aborted) return;
          const req: ViewInstanceMoveReq = { instance_id: cur.instance.id, expected_version: cur.node_version, clear_tier: tier };
          if (hub.outbox) {
            const op = await queueViewsOp({
              doc, hub, signal: opts.signal, pending: `Resetting ${tier}\u2026`,
              enqueue: () => hub.enqueueMove(req, `Reset ${tier} placement`),
              done: () => ({ tone: 'ok', message: `Reset ${tier} placement` }),
            });
            if (!op) return;
            modal.close();
            opts.onMoved?.(hub.snapshot.peek().instances.find((r) => r.instance.id === cur.instance.id) ?? cur);
            return;
          }
          const resp = await hub.api.moveInstance(req, modal.ac.signal);
          hub.upsertInstance(resp.record); modal.close(); opts.onMoved?.(resp.record);
        } catch (err) { if (!isAbortError(err)) showErr(errEl, formatErrorMessage(err)); }
      },
    }));
  }
  modal.body.append(mkLabeled(doc, 'Surface', surfSel), pageBox, gridRow, ...(extra.childNodes.length ? [extra] : []), errEl);
  const applyBtn = mkButton(doc, 'Apply', {
    variant: 'primary', size: 'md', action: 'apply-move',
    onAction: async () => {
      showErr(errEl, null);
      const nextSlug = pageSlugInp.value.trim() || fallbackSlug;
      if (surface === 'page' && !isValidPageSlug(nextSlug)) { showErr(errEl, `Invalid page slug '${nextSlug}' (v_<slug>, <= 32 chars).`); return; }
      setBusy(applyBtn, true);
      try {
        const cur = await latest();
        if (modal.ac.signal.aborted) return;
        const resize = buildResizeMove(cur, tier, colSpan, rowSpan), surfChg = surface !== cur.instance.surface;
        const pageChg = surface === 'page' && (nextSlug !== (cur.instance.placement.page_slug ?? '') || pageNav !== (cur.instance.placement.page_nav ?? 'none'));
        if (!resize && !surfChg && !pageChg) { modal.close(); return; }
        const req: ViewInstanceMoveReq = {
          instance_id: cur.instance.id, expected_version: cur.node_version,
          ...((surfChg || pageChg) && { surface, ...(surface === 'page' && { page_slug: nextSlug, page_nav: pageNav }) }),
          ...(resize?.tier_deltas && { tier_deltas: resize.tier_deltas }),
        };
        if (hub.outbox) {
          const op = await queueViewsOp({
            doc, hub, signal: opts.signal, pending: `Updating ${tier} placement\u2026`,
            enqueue: () => hub.enqueueMove(req, `Update ${tier} placement`),
            done: () => ({ tone: 'ok', message: `Updated ${tier} placement` }),
            onAcked: () => {
              const committed = hub.snapshot.peek().instances.find((r) => r.instance.id === hub.resolveInstanceId(cur.instance.id));
              if (committed) opts.onMoved?.(committed);
            },
          });
          if (!op) return;
          modal.close();
          opts.onMoved?.(hub.snapshot.peek().instances.find((r) => r.instance.id === cur.instance.id) ?? cur);
          return;
        }
        const resp = await hub.api.moveInstance(req, modal.ac.signal);
        hub.upsertInstance(resp.record);
        toast({ document: doc, tone: 'ok', message: `Updated ${tier} placement` });
        modal.close(); opts.onMoved?.(resp.record);
      } catch (err) { if (!isAbortError(err)) showErr(errEl, formatErrorMessage(err)); }
      finally { setBusy(applyBtn, false); }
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
  readonly nav?: ViewsNavHost;
}): HTMLElement[] {
  const { doc, hub, signal, instance: inst, cls, offline, onPromotedPage, navigate, refreshPages, nav } = opts;
  const i = inst.instance, runner = mkInstRunner(doc, hub, signal), out: HTMLElement[] = [], offDis = offline && !hub.outbox;
  const mvBtn = (label: string, variant: 'secondary' | 'ghost', action: string, key: string, pending: string, req: ViewInstanceMoveReq, msg: string, after?: () => void) =>
    mkButton(doc, label, {
      variant, action, disabled: offDis,
      onAction: () => {
        if (hub.outbox) {
          after?.();
          void queueViewsOp({
            doc, hub, signal, pending,
            enqueue: () => hub.enqueueMove(req, msg),
            done: () => ({ tone: 'ok', message: msg }),
            onAcked: () => { void refreshPages(); },
          });
          return;
        }
        void runner.run(key, pending, async () => {
          const r = (await hub.api.moveInstance(req, signal)).record;
          after?.(); hub.upsertInstance(r); await refreshPages();
          return { value: r, toast: { tone: 'ok', message: msg } };
        });
      },
    });
  const base = { instance_id: i.id, expected_version: inst.node_version };
  if (i.surface === 'page' && i.placement.page_slug) {
    const p = i.placement.page_slug;
    const isPinned = nav ? nav.pinned.peek().includes(p) : (i.placement.page_nav ?? 'none') !== 'none';
    const pin = !isPinned, nextNav: PageNavMode = pin ? 'primary' : 'none';
    const lastPinned = Boolean(nav && isPinned && !nav.canUnpin.peek());
    if (!onPromotedPage) out.push(mkButton(doc, 'Open page', { action: 'host-open-page', onAction: async () => { await refreshPages(); navigate({ view: p }); } }));
    const pinBtn = nav
      ? mkButton(doc, pin ? 'Pin to nav' : 'Unpin nav', {
          variant: 'ghost', action: 'host-toggle-page-nav', disabled: offDis || lastPinned,
          ...(lastPinned ? { title: 'Keep at least one view pinned' } : {}),
          onAction: () => {
            const res = nav.setPinned(p, pin);
            if (res.reason === 'unknown') {
              void refreshPages().then(() => { if (!signal.aborted) nav.setPinned(p, pin); }, () => {});
            }
          },
        })
      : mvBtn(pin ? 'Pin to nav' : 'Unpin nav', 'ghost', 'host-toggle-page-nav', `nav:${i.id}`, `Updating ${p}\u2026`,
          { ...base, surface: 'page', page_slug: p, page_nav: nextNav }, `${pin ? 'Pinned' : 'Unpinned'} ${p}`);
    pinBtn.dataset['pinned'] = isPinned ? 'true' : 'false';
    out.push(pinBtn);
    const sup = cls?.class.supported_surfaces;
    const ds: ViewSurface = !sup?.length || sup.includes('grid') ? 'grid' : (sup.find((s) => s !== 'page') ?? 'grid');
    out.push(mvBtn('Demote page', 'ghost', 'host-demote-page', `dem:${i.id}`, `Demoting ${p}\u2026`,
      { ...base, surface: ds }, `Demoted ${p}`, () => { if (onPromotedPage) navigate({ view: 'views', tab: 'dashboard', view_id: i.id }, true); }));
  } else if (!i.detached_snapshot && (!cls || ((cls.class.lifecycle === 'active' || cls.class.lifecycle === 'deprecated') && cls.class.supported_surfaces.includes('page')))) {
    const p = defaultPageSlugForClass(cls?.class.slug ?? i.class_id.replace(/^vc_/, ''));
    out.push(mvBtn('Promote to page', 'secondary', 'host-promote-page', `pro:${i.id}`, `Promoting ${p}\u2026`,
      { ...base, surface: 'page', page_slug: p, page_nav: 'none' }, `Promoted to ?view=${p}`));
  }
  return out;
}

const instBusy = new WeakMap<ViewsHub, Set<string>>();
const busySet = (hub: ViewsHub): Set<string> => {
  let s = instBusy.get(hub);
  if (!s) instBusy.set(hub, (s = new Set()));
  return s;
};
const mkInstRunner = (doc: Document, hub: ViewsHub, sig: AbortSignal) =>
  createViewsActionRunner(doc, sig, { isOffline: hub.isOffline, onConflict: () => { void hub.refresh({ force: true }); } });

async function setInstLifecycle(
  doc: Document,
  hub: ViewsHub,
  rec: ViewInstanceRecord,
  label: string,
  sig: AbortSignal,
  restore: boolean,
  onSoftClosed?: (closed: ViewInstanceRecord, undo?: () => Promise<boolean>) => void,
  onManifestDirty?: () => Promise<void> | void,
): Promise<ViewInstanceRecord | null> {
  const effSig = restore && sig.aborted ? AbortSignal.timeout(15_000) : sig;
  if (effSig.aborted) return null;
  const id = rec.instance.id, set = busySet(hub);
  if (hub.outbox) {
    if (set.has(id)) return null;
    set.add(id);
    try {
      const rid = hub.resolveInstanceId(id);
      const base = (restore ? hub.snapshot.peek().instances.find((x) => x.instance.id === rid || x.instance.id === id) : undefined) ?? rec;
      const ver = restore ? Math.max(base.node_version, getObMaps(hub.outbox).vers.get(rid) ?? 0) : rec.node_version;
      const nextRec: ViewInstanceRecord = {
        ...base, node_version: ver,
        instance: { ...base.instance, id: restore ? rid : base.instance.id, lifecycle: restore ? 'active' : 'soft_closed', ...(!restore && { soft_close_expires_ms: Date.now() + DEFAULT_SOFT_CLOSE_TTL_MS }) },
      };
      let undoFn: (() => Promise<boolean>) | undefined, runUndo: (() => Promise<void>) | undefined;
      const op = await queueViewsOp({
        doc, hub, signal: effSig,
        pending: `${restore ? 'Restoring' : 'Removing'} ${label}\u2026`,
        enqueue: () => hub.enqueueDelete({
          instance_id: restore ? rid : id,
          expected_version: ver,
          ...(restore ? { restore: true } : { undoable_ttl_ms: DEFAULT_SOFT_CLOSE_TTL_MS }),
        }, restore ? nextRec : base, `${restore ? 'Restore' : 'Remove'} ${label}`),
        done: (enq) => {
          if (restore) return { tone: 'ok', message: `Restored ${label}` };
          undoFn = async () => {
            if (await hub.cancelPendingOp(enq.clientOpId, false)) return true;
            const st = hub.outbox?.outbox.peek().find((e) => e.clientOpId === enq.clientOpId)?.status;
            if (st === 'conflict' || st === 'failed' || st === 'unknown') return false;
            return Boolean(await restoreInstance(doc, hub, nextRec, label, sig, onManifestDirty));
          };
          runUndo = async () => { await undoFn!(); };
          return { tone: 'neutral', message: `Removed ${label}`, durationMs: 10_000, undo: runUndo, undoLabel: 'Undo' };
        },
        onAcked: () => { if (rec.instance.surface === 'page') void onManifestDirty?.(); },
      });
      if (!op) return null;
      if (!restore) {
        if (rec.instance.surface === 'page' && !hub.isOffline()) void onManifestDirty?.();
        onSoftClosed?.(nextRec, undoFn);
        if (runUndo) defaultUndoStack.push({ id: mintClientOpId(), commandId: 'views.instance.delete', label: `Remove ${label}`, timestamp: Date.now(), source: 'pointer', undo: runUndo });
      }
      return nextRec;
    } finally {
      set.delete(id);
    }
  }
  const runner = mkInstRunner(doc, hub, effSig);
  if (hub.isOffline()) { runner.warnOffline(); return null; }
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
      return { value: r, toast: { tone: 'neutral', message: `Removed ${label}`, durationMs: 10_000, undo, undoLabel: 'Undo' } };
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
  onSoftClosed?: (closed: ViewInstanceRecord, undo?: () => Promise<boolean>) => void,
  onManifestDirty?: () => Promise<void> | void,
): Promise<ViewInstanceRecord | null> =>
  setInstLifecycle(doc, hub, rec, label, sig, false, onSoftClosed, onManifestDirty);

export interface AddDashboardInstanceOpts {
  readonly doc: Document;
  readonly hub: ViewsHub;
  readonly cls: ViewClassRecord;
  readonly workbenchId: string;
  readonly containerId?: string;
  readonly signal: AbortSignal;
  readonly onCreated?: (rec: ViewInstanceRecord) => void;
  readonly onUndone?: (closed: ViewInstanceRecord) => void;
  readonly onViewDashboard?: (rec: ViewInstanceRecord) => void;
  readonly onManifestDirty?: () => Promise<void> | void;
  readonly onFailed?: () => void;
}

/** Places a grid-capable view on the dashboard with a 0 ms overlay, dedup, Undo, and rollback. */
export async function addDashboardInstance(opts: AddDashboardInstanceOpts): Promise<ViewInstanceRecord | null> {
  const { doc, hub, cls, workbenchId, containerId, signal } = opts;
  if (signal.aborted) return null;
  const c = cls.class, label = c.title || c.slug, toasts = createWorkingToasts(doc, signal);
  if (!isClassInstantiable(c)) {
    toasts.emit({ tone: 'warn', message: `${label} cannot be placed on the dashboard.`, durationMs: 4000 });
    return null;
  }
  if (isClassTainted(c)) {
    toasts.emit({ tone: 'warn', message: `${ERR_TAINT_BLOCKED}: ${label} is read-only.`, durationMs: 4000 });
    return null;
  }
  if (!hub.outbox && hub.isOffline()) {
    toasts.emit({ tone: 'warn', title: 'Unavailable offline', description: 'Reconnect to update views.', durationMs: 3000 });
    return null;
  }
  const key = `add:${workbenchId}\0${containerId ?? ''}\0${c.id}`, set = busySet(hub);
  if (set.has(key)) return null;
  set.add(key);
  const ep = hub.scopeEpoch();
  const curGrid = filterDashboardInstances(hub.snapshot.peek().instances, {
    workbenchId, surface: 'grid', ...(containerId && { containerId }),
  });
  const order = curGrid.reduce((m, r) => Math.max(m, r.instance.placement.order + 1), curGrid.length);
  const defaults: Record<string, JsonValue> = {};
  for (const [k, def] of Object.entries(c.params_schema)) {
    if (def.default !== undefined && !isProtoKey(k)) defaults[k] = def.default;
  }
  const opId = mintClientOpId();
  const pendingId = viewsTempId('vi_pending_', opId);
  const pendingRec: ViewInstanceRecord = {
    node_version: 0, owner: '', updated_at_ms: Date.now(),
    instance: {
      id: pendingId, class_id: c.id, upgrade_policy: 'follow_latest', surface: 'grid',
      placement: { workbench_id: workbenchId, ...(containerId && { container_id: containerId }), order, size_slot: c.default_size_slot, pinned: false },
      param_values: defaults, filter_state: {}, lifecycle: 'constructing',
    },
  };
  const req = {
    class_id: c.id, workbench_id: workbenchId, surface: 'grid' as const,
    ...(containerId && { container_id: containerId }), order,
  };
  if (hub.outbox) {
    const wt = toasts.open(`Adding ${label} to dashboard\u2026`);
    let held = true;
    const rel = (): void => { if (held) { held = false; set.delete(key); } };
    try {
      const op = await hub.enqueueCreate(req, pendingRec, `Add ${label} to dashboard`, opId);
      if (!op || signal.aborted || hub.scopeEpoch() !== ep) { rel(); toasts.dismiss(wt); return null; }
      const undo = async (): Promise<void> => {
        if (hub.scopeEpoch() !== ep) return;
        if (await hub.cancelPendingOp(op.clientOpId, true)) { rel(); if (!signal.aborted) opts.onUndone?.(pendingRec); return; }
        const rid = hub.resolveInstanceId(pendingId);
        const cur = hub.snapshot.peek().instances.find((x) => x.instance.id === rid || x.instance.id === pendingId);
        if (!cur || !isLiveInstance(cur)) return;
        const uSig = signal.aborted ? AbortSignal.timeout(15_000) : signal;
        await softCloseInstance(doc, hub, cur, label, uSig, (closed) => { if (!signal.aborted) opts.onUndone?.(closed); }, opts.onManifestDirty);
      };
      defaultUndoStack.push({ id: mintClientOpId(), commandId: 'views.instance.create', label: `Add ${label} to dashboard`, timestamp: Date.now(), source: 'pointer', undo });
      const liveRec = (): ViewInstanceRecord => {
        const rid = hub.resolveInstanceId(pendingId);
        return hub.snapshot.peek().instances.find((x) => x.instance.id === rid || x.instance.id === pendingId) ?? pendingRec;
      };
      if (hub.isOffline()) rel();
      watchViewsOp({
        outbox: hub.outbox, opId: op.clientOpId, toasts, wt, signal, isOffline: hub.isOffline,
        queuedMessage: `Queued ${label} for dashboard`,
        done: {
          tone: 'ok', message: `Added ${label} to dashboard`, durationMs: 10_000,
          undo, undoLabel: 'Undo',
          ...(opts.onViewDashboard && {
            action: { label: 'View dashboard', onAction: () => { if (!signal.aborted && hub.scopeEpoch() === ep) opts.onViewDashboard?.(liveRec()); } },
          }),
        },
        onAcked: () => { rel(); if (!signal.aborted && hub.scopeEpoch() === ep) opts.onCreated?.(liveRec()); },
        onParked: rel,
        onCancelled: rel,
        onConflict: () => { rel(); opts.onFailed?.(); },
        onFailed: () => { rel(); opts.onFailed?.(); },
      });
      signal.addEventListener('abort', rel, { once: true });
      return pendingRec;
    } catch (e) {
      rel();
      if (signal.aborted || hub.scopeEpoch() !== ep || isAbortError(e) || viewErrorStatus(e) === 401) { toasts.dismiss(wt); return null; }
      const tone = (e as { code?: string })?.code === ERR_TAINT_BLOCKED || isViewConflictError(e) ? 'warn' : 'danger';
      toasts.settle(wt, { tone, message: formatErrorMessage(e), durationMs: 5000 });
      opts.onFailed?.();
      return null;
    }
  }
  const ov = hub.overlayInstance(pendingId, () => pendingRec);
  const wt = toasts.open(`Adding ${label} to dashboard\u2026`);
  try {
    const r = await hub.api.createInstance(req, signal);
    if (signal.aborted || hub.scopeEpoch() !== ep) { ov.rollback(); toasts.dismiss(wt); return null; }
    ov.commit(r);
    opts.onCreated?.(r);
    const undo = async (): Promise<void> => {
      if (hub.scopeEpoch() !== ep) return;
      const cur = hub.snapshot.peek().instances.find((x) => x.instance.id === r.instance.id) ?? r;
      if (!isLiveInstance(cur)) return;
      const uSig = signal.aborted ? AbortSignal.timeout(15_000) : signal;
      await softCloseInstance(doc, hub, cur, label, uSig, (closed) => { if (!signal.aborted) opts.onUndone?.(closed); }, opts.onManifestDirty);
    };
    defaultUndoStack.push({ id: mintClientOpId(), commandId: 'views.instance.create', label: `Add ${label} to dashboard`, timestamp: Date.now(), source: 'pointer', undo });
    toasts.settle(wt, {
      tone: 'ok', message: `Added ${label} to dashboard`, durationMs: 10_000,
      undo, undoLabel: 'Undo',
      ...(opts.onViewDashboard && {
        action: { label: 'View dashboard', onAction: () => { if (!signal.aborted && hub.scopeEpoch() === ep) opts.onViewDashboard?.(r); } },
      }),
    });
    return r;
  } catch (e) {
    ov.rollback();
    if (signal.aborted || hub.scopeEpoch() !== ep || isAbortError(e) || viewErrorStatus(e) === 401) {
      toasts.dismiss(wt);
      return null;
    }
    const conflict = isViewConflictError(e);
    toasts.settle(wt, { tone: conflict ? 'warn' : 'danger', message: formatErrorMessage(e), durationMs: 5000 });
    if (conflict) void hub.refresh({ force: true });
    return null;
  } finally {
    set.delete(key);
  }
}

/** Opens the 3-phase View Class deletion dialog (impact plan -> policy select -> <imp-confirm-gate>). */
export function openDeleteClassDialog(opts: {
  readonly doc: Document;
  readonly hub: ViewsHub;
  readonly signal: AbortSignal;
  readonly target: ViewClassRecord;
  readonly returnFocus?: HTMLElement | null;
  readonly onDeleted?: (classId: string) => void;
}): void {
  const { doc, hub, target } = opts;
  const cls = target.class;
  for (const cur of Array.from(doc.querySelectorAll?.<ImpDialog>('[data-part="views-delete-dialog"]') ?? [])) {
    if (cur.open && cur.dataset['classId'] === cls.id) {
      (cur.querySelector?.<HTMLElement>('[data-part="delete-instance-policy"] [data-part="trigger"], button') ?? cur).focus({ preventScroll: true });
      return;
    }
    cur.dataset['replacing'] = '1';
    cur.close?.('programmatic', { restoreFocus: false });
    if (cur.open) cur.open = false;
    cur.remove();
  }
  const modal = mountModal(doc, opts.signal, {
    title: `Delete view · ${cls.title}`,
    description: 'Select policies and confirm. Shared Store data is never deleted.',
    part: 'views-delete-dialog',
    size: 'md',
    ...(opts.returnFocus && { returnFocus: opts.returnFocus }),
  });
  modal.dlg.dataset['classId'] = cls.id;

  let instancePolicy: InstanceDeletionPolicy = 'block_if_active';
  let dataPolicy: DataDeletionPolicy = 'retain';
  let plan: ClassDeletionPlan | null = null;
  let planLoading = false;
  let planGen = 0;

  const offNote = Object.assign(doc.createElement('imp-callout'), {
    title: `Offline (${ERR_OFFLINE_ONE_WAY})`, textContent: 'View deletion is blocked while offline.', hidden: true,
  });
  offNote.setAttribute('tone', 'warn');
  offNote.dataset['part'] = 'delete-offline-note';
  const instSel = mkSelect(doc, 'Instance policy', 'delete-instance-policy', (v) => { instancePolicy = v as InstanceDeletionPolicy; void loadPlan(); });
  syncSelect(instSel, INSTANCE_POLICY_OPTS, instancePolicy);
  const dataSel = mkSelect(doc, 'Data policy', 'delete-data-policy', (v) => { dataPolicy = v as DataDeletionPolicy; void loadPlan(); });
  syncSelect(dataSel, DATA_POLICY_OPTS, dataPolicy);
  const polGrid = el(doc, 'div', 'vw-form-grid');
  polGrid.append(mkLabeled(doc, 'Instance policy', instSel), mkLabeled(doc, 'Owned data policy', dataSel));
  const includeOthersCb = mkCheckbox(doc, 'Include other principals pinned instances', 'delete-include-others', false);
  includeOthersCb.hidden = true;
  const impactBox = el(doc, 'div', 'vw-impact');
  impactBox.dataset['part'] = 'delete-impact';
  const blockNote = Object.assign(doc.createElement('imp-callout'), { hidden: true }), blockText = el(doc, 'span');
  blockNote.setAttribute('tone', 'warn');
  blockNote.dataset['part'] = 'delete-blocked-note';
  blockNote.appendChild(blockText);
  const errEl = mkErrorLine(doc, 'delete-error');
  const gate = doc.createElement('imp-confirm-gate') as ImpConfirmGate;
  Object.assign(gate, { variant: 'inline', tone: 'danger', reversibility: 'one-way', requireTrusted: true, hidden: true, onCancel: () => modal.close() });
  gate.dataset['part'] = 'delete-confirm-gate';
  gate.addEventListener('imp-close', (e) => e.stopPropagation(), { signal: modal.ac.signal });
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
      hub.purgeDeletedArtifacts?.({
        ...(resp.lifecycle === 'deleted' ? { classId: cls.id, slug: cls.slug } : { evictClassId: cls.id }),
        instanceIds: resp.cascaded_instance_ids,
      });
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
    if (planLoading && !plan) { syncChildren(impactBox, [el(doc, 'p', 'vw-muted', 'Loading impact plan\u2026')]); gate.hidden = true; gate.open = false; return; }
    if (!plan) {
      syncChildren(impactBox, [el(doc, 'p', 'vw-muted', offline ? `Unavailable offline (${ERR_OFFLINE_ONE_WAY}).` : 'No plan.')]);
      gate.hidden = true; gate.open = false; return;
    }
    const od = plan.owned_data_summary;
    const totalOwned = od.view_records + od.view_annotations + od.view_saved_filters + od.view_rollups;
    const dl = el(doc, 'dl', 'vw-kv');
    const kv = (k: string, v: string, mono = false): void => addKvRow(doc, dl, k, v, mono);
    kv('Live instances', formatCount(plan.live_instances.length), true);
    kv('Owned records', `${formatCount(totalOwned)} (${formatCount(od.view_revisions)} rev, ${formatBytes(od.estimated_bytes)})`, true);
    kv('Owned triggers', formatCount(plan.owned_triggers.length), true);
    kv('Disk mirror', od.disk_mirror_path ?? 'None', Boolean(od.disk_mirror_path));
    kv('Owned Markdown', od.markdown_paths.join(', ') || 'None');
    kv('Shared reads (untouched)', plan.shared_reads_untouched.map(formatSharedSource).join(', ') || 'None');
    kv('Cross-app refs cleaned', formatCrossAppImpact(plan.cross_app_impact));
    kv('Surfaces removed', plan.registered_surfaces.length ? `${formatCount(plan.registered_surfaces.length)} (${plan.registered_surfaces.join(', ')})` : 'None');
    kv('Plan hash', plan.plan_hash.slice(0, 16), true);
    const nodes: Node[] = [dl];
    if (plan.live_instances.length) {
      const list = el(doc, 'ul', 'vw-impact-list');
      for (const li of plan.live_instances) {
        const item = el(doc, 'li', 'vw-impact-item');
        item.append(
          el(doc, 'span', 'vw-mono', li.id), mkBadge(doc, li.surface, 'neutral', 'outline'),
          mkBadge(doc, li.workbench_scope, 'neutral', 'outline'), el(doc, 'span', 'vw-muted', li.owner),
          ...(li.pinned ? [mkBadge(doc, 'pinned', 'warn')] : []),
        );
        list.appendChild(item);
      }
      nodes.push(list);
    }
    syncChildren(impactBox, nodes);
    includeOthersCb.hidden = !(instancePolicy === 'cascade_remove' && plan.live_instances.some((i) => i.pinned && i.owner !== target.owner));
    const blocked = instancePolicy === 'block_if_active' && plan.live_instances.length > 0;
    blockNote.hidden = !blocked;
    if (blocked) {
      blockNote.title = `Blocked (${ERR_VIEW_CLASS_IN_USE})`;
      setText(blockText, `${plan.live_instances.length} live instance(s). Select Detach or Cascade to proceed.`);
    }
    if (blocked || planLoading) { gate.open = false; gate.hidden = true; return; }
    Object.assign(gate, {
      hidden: false, title: plan.confirm.title, description: `${plan.confirm.summary} ${plan.confirm.blast_radius}`.trim(),
      confirmLabel: plan.confirm.confirm_label || 'Delete view', cancelLabel: plan.confirm.cancel_label || 'Cancel',
      tone: plan.confirm.tone === 'warn' ? 'warn' : 'danger',
      requireMatch: plan.confirm.require_match ?? (dataPolicy === 'purge_now' ? cls.slug : ''),
    });
    gate.dataset['offline'] = String(offline);
    if (!gate.open) gate.open = true;
  };

  const loadPlan = async (): Promise<void> => {
    const gen = ++planGen; showErr(errEl, null);
    if (hub.isOffline()) { planLoading = false; renderImpact(); return; }
    planLoading = true; renderImpact();
    try {
      const next = await hub.api.deletePlan({ class_id: cls.id, instance_policy: instancePolicy, data_policy: dataPolicy }, modal.ac.signal);
      if (gen === planGen && !modal.ac.signal.aborted) plan = next;
    } catch (err) { if (gen === planGen && !isAbortError(err)) showErr(errEl, formatErrorMessage(err)); }
    finally { if (gen === planGen) { planLoading = false; renderImpact(); } }
  };
  const stopOff = effect(() => { void hub.snapshot.value.offline; renderImpact(); });
  modal.ac.signal.addEventListener('abort', stopOff, { once: true });
  void loadPlan();
}

const fmtPageLayout = (pg: ViewPageSpec, fb: string): string => {
  const pri = pg.widget ?? pg.frame_url ?? fb;
  return pg.layout === 'split' ? `split · ${pri} -> ${pg.detail_widget ?? pg.detail_frame_url ?? '—'}${pg.detail_param ? ` (${pg.detail_param})` : ''}` : `pane · ${pri}`;
};

export function buildPageViewCard(
  doc: Document, c: ViewClassBody, params: JsonObject, onOpen?: (intent: Record<string, unknown>) => void,
): HTMLElement {
  const pg = c.page, box = el(doc, 'div', 'vw-stack'), dl = el(doc, 'dl', 'vw-kv');
  box.dataset['part'] = 'page-view-card';
  const kv = (k: string, v: string, mono = false): void => addKvRow(doc, dl, k, v, mono);
  const intent = buildOpenPageIntent(c, params);
  if (pg) {
    const pairs = intent ? Object.entries(intent).filter(([, v]) => v != null) : [];
    const qs = pairs.length ? pairs.map(([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(String(v))}`).join('&') : `view=${encodeURIComponent(pg.page_id)}`;
    kv('Route', `/?${qs}`, true);
  } else if (typeof c.spec['block_kind'] === 'string') {
    kv('Block', c.spec['block_kind'], true);
  }
  if (c.plugin) kv('Plugin', `${c.plugin} (${describeOriginBadge(c.origin).label})`);
  if (pg) {
    kv('Layout', fmtPageLayout(pg, c.paradigm), true);
    const navB = describeNavBadge(pg.nav);
    if (navB) kv('Navigation', `${navB.label} · ${pg.nav_order}${pg.slash ? ` · /${pg.slash}` : ''}`);
    if (pg.params?.length) kv('URL params', pg.params.join(', '), true);
    if (pg.aux_views?.length) kv('Aux views', pg.aux_views.map((a) => `${a.id} (${a.contexts.join('/')})`).join(', '), true);
  } else if (c.supported_surfaces.length) {
    kv('Surfaces', c.supported_surfaces.join(', '), true);
  }
  kv('Trust', `${c.ring} (${c.trust})`, true);
  box.append(...(c.description ? [el(doc, 'p', 'vw-muted', c.description)] : []), dl);
  if (intent && onOpen) {
    const row = el(doc, 'div', 'vw-row-actions');
    row.appendChild(mkButton(doc, `Open ${c.title}`, { variant: 'primary', action: 'surface-open-view', onAction: () => onOpen(intent) }));
    box.appendChild(row);
  }
  return box;
}

export function appendInspectDetails(
  doc: Document, wrap: HTMLElement, c: ViewClassBody, det: ViewClassGetResp | null,
  offline: boolean, specOpen: boolean, onRevert: (version: number) => void, overlaySlot?: HTMLElement,
  revOpen = false,
): void {
  if (c.description) wrap.appendChild(el(doc, 'p', 'vw-muted', c.description));
  const dl = el(doc, 'dl', 'vw-kv'), pg = c.page;
  const kv = (k: string, v: string, mono = false): void => addKvRow(doc, dl, k, v, mono);
  kv('View ID', c.id, true);
  if (c.plugin) kv('Plugin', c.plugin, true);
  kv('Slug', c.slug, true);
  kv('Paradigm', c.paradigm, true);
  kv('Origin / Ring', `${describeOriginBadge(c.origin).label} (${c.origin}) · ${c.ring} (${c.trust})`);
  if (pg) {
    kv('Route', `/?view=${pg.page_id}${pg.slash ? ` (/${pg.slash})` : ''}`, true);
    kv('Navigation', `${pg.nav} · order ${pg.nav_order}`);
    kv('Layout / Widget', fmtPageLayout(pg, '—'), true);
    kv('Parameters', pg.params?.join(', ') || 'None', true);
    if (pg.filter_params?.length) kv('Filter params', pg.filter_params.join(', '), true);
    if (pg.representations?.length) kv('Representations', pg.representations.join(', '), true);
    if (pg.aliases?.length) kv('Aliases', pg.aliases.map((a) => a.id).join(', '), true);
    if (pg.aux_views?.length) kv('Aux views', pg.aux_views.map((a) => `${a.id} · ${a.paradigm} (${a.contexts.join('/')})`).join(', '), true);
  }
  kv('Versions', `v${c.class_version} · LKG v${c.lkg_version}${c.prev_version ? ` · prev v${c.prev_version}` : ''}${c.staged_version ? ` · staged v${c.staged_version}` : ''}`, true);
  if (c.paradigm === 'imp.view@1') kv('Sources', `${countViewSources(c.spec)} / ${MAX_VIEW_SOURCES}`, true);
  kv('Spec SHA-256', c.spec_sha256.slice(0, 16), true);
  if (det) kv('Disk mirror', `${describeMirrorState(det.mirror_state).label}${c.disk_mirror_path ? ` (${c.disk_mirror_path})` : ''}`);
  kv('Capabilities', c.granted_manifest.capabilities.join(', ') || 'ui.read', true);
  kv('Shared reads', c.data_ownership.shared_reads.map(formatSharedSource).join(', ') || 'None');
  kv('Owned collections', c.data_ownership.owned_data?.record_collections?.map((rc) => rc.name).join(', ') || 'None');
  kv('Ephemeral keys', c.data_ownership.ephemeral_keys?.join(', ') || 'None');
  if (c.param_migrations?.length) kv('Migrations', `${c.param_migrations.length}`, true);
  wrap.append(dl, ...(overlaySlot ? [overlaySlot] : []));

  const revs = det?.revisions ?? [];
  if (revs.length) {
    const ul = el(doc, 'ul', 'vw-rev-list');
    for (const r of [...revs].sort((a, b) => b.version - a.version)) {
      const li = el(doc, 'li', 'vw-rev-item'), meta = el(doc, 'div', 'vw-rev-meta');
      meta.append(
        el(doc, 'span', 'vw-mono', `v${r.version}`), el(doc, 'span', 'vw-muted', r.summary || r.spec_sha256.slice(0, 10)),
        ...(r.version === c.lkg_version ? [mkBadge(doc, 'LKG', 'ok')] : []),
        ...(r.staged ? [mkBadge(doc, 'staged', 'warn')] : []),
      );
      li.appendChild(meta);
      if (!r.staged && r.version !== c.class_version && c.lifecycle !== 'trashed') {
        li.appendChild(mkButton(doc, `Revert to v${r.version}`, { variant: 'ghost', action: `revert-v${r.version}`, disabled: offline, onAction: () => onRevert(r.version) }));
      }
      ul.appendChild(li);
    }
    wrap.appendChild(mkDetails(doc, 'revisions-details', `Revisions (${formatCount(revs.length)})`, revOpen, ul));
  }
  wrap.appendChild(mkDetails(doc, 'spec-details', 'Spec JSON', specOpen, el(doc, 'pre', 'vw-code', JSON.stringify(c.spec, null, 2))));
}

/** Builds the typed URL/filter defaults Configure form for a projected `[[ui.pages]]` View Class. */
export function buildPageConfigForm(opts: {
  readonly doc: Document;
  readonly cls: ViewClassBody;
  readonly saved: JsonObject;
  readonly baseParams?: JsonObject;
  readonly toasts: ReturnType<typeof createWorkingToasts>;
  readonly onCommit: (next: JsonObject, open: boolean) => void;
}): HTMLElement {
  const { doc, cls: c, saved, baseParams, toasts, onCommit } = opts;
  const form = el(doc, 'div', 'vw-stack');
  form.dataset['part'] = 'page-config-form';
  form.appendChild(el(doc, 'p', 'vw-muted', `Local URL & filter defaults for /?view=${c.page?.page_id ?? c.slug}.`));
  const filterSet = new Set(c.page?.filter_params), readers = new Map<string, () => string>(), entries = configurablePageParams(c);
  if (!entries.length) form.appendChild(el(doc, 'p', 'vw-muted', 'No configurable URL parameters.'));
  for (const [name, def] of entries) {
    const cur = Object.hasOwn(saved, name) ? saved[name] : (baseParams?.[name] ?? def.default);
    const inp = mkInput(doc, { label: def.label || name, part: `param-${name}`, value: formatParamValue(def, cur) });
    readers.set(name, () => inp.value);
    form.appendChild(mkLabeled(doc, `${def.label || name} (${filterSet.has(name) ? 'filter' : c.page?.detail_param === name ? 'detail' : 'url'})`, inp, def.description));
  }
  const errEl = mkErrorLine(doc, 'config-error');
  const collect = (): JsonObject | null => {
    showErr(errEl, null);
    const out: Record<string, JsonValue> = {};
    for (const [name, def] of entries) {
      const p = parseParamInput(name, def, readers.get(name)!());
      if (!p.ok) { showErr(errEl, p.error); return null; }
      if (p.value !== undefined && String(p.value).trim()) out[name] = p.value;
    }
    return out;
  };
  const apply = (next: JsonObject, pending: string, done: string, open: boolean): void => {
    const prev: JsonObject = { ...saved }, wt = toasts.open(pending);
    onCommit(next, open);
    const undo = (): void => { onCommit(prev, false); toasts.emit({ tone: 'neutral', message: `Restored ${c.title} defaults` }); };
    defaultUndoStack.push({ id: mintClientOpId(), commandId: 'views.page.defaults', label: `Update ${c.title} defaults`, timestamp: Date.now(), source: 'pointer', undo });
    toasts.settle(wt, { tone: 'ok', message: done, undo, undoLabel: 'Undo' });
  };
  const save = (open: boolean): void => { const n = collect(); if (n) apply(n, `${open ? 'Opening' : 'Saving'} ${c.title}\u2026`, `Saved ${c.title} defaults`, open); };
  const actRow = el(doc, 'div', 'vw-row-actions');
  actRow.append(
    mkButton(doc, 'Open view', { variant: 'primary', action: 'save-and-open-page', onAction: () => save(true) }),
    mkButton(doc, 'Save defaults', { action: 'save-page-defaults', onAction: () => save(false) }),
    mkButton(doc, 'Reset', { variant: 'ghost', action: 'reset-page-defaults', onAction: () => apply({}, `Resetting ${c.title}\u2026`, `Reset ${c.title} defaults`, false) }),
  );
  form.append(errEl, actRow);
  return form;
}
