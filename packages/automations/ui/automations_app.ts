// Lazy-loaded Automations view controller (`automations.automations`, `/?view=automations`).
// Pure Direct-Store `/stores/<id>/api/v1/*` CRUD, edge-backed run history,
// 0 ms optimistic pause/resume with CAS rollback, <imp-confirm-gate> delete,
// and live Store SSE sync (zero BFF routes, zero polling).

import '@imp/components/badge';
import '@imp/components/button';
import '@imp/components/callout';
import '@imp/components/chip';
import '@imp/components/drawer';
import '@imp/components/field';
import '@imp/components/filter_box';
import '@imp/components/icon';
import '@imp/components/input';
import '@imp/components/scroll';
import '@imp/components/select';
import '@imp/components/skeleton';
import '@imp/components/state_card';
import '@imp/components/switch';
import '@imp/components/tabs';
import '@imp/components/textarea';
import type { ImpChip } from '@imp/components/chip';
import { confirmGate } from '@imp/components/confirm_gate';
import type { ImpDrawer } from '@imp/components/drawer';
import type { FilterBoxQueryDetail, ImpFilterBox } from '@imp/components/filter_box';
import { createWorkingToasts } from '@imp/components/toast';
import { announce } from '@imp/core/focus';
import {
  MISSING_VALUE,
  escapeApprovalText,
  formatCount,
  formatDate,
  formatRelativeTime,
} from '@imp/core/format';
import type { WidgetContext } from '@imp/core/widgets';
import {
  AutomationsApiError,
  type AutomationsApiOptions,
  createAutomation,
  deleteAutomation,
  fetchAutomationRuns,
  fetchAutomationsSnapshot,
  setAutomationEnabled,
  subscribeAutomationEvents,
  triggerAutomationRunNow,
  updateAutomation,
} from './automations_api.js';
import {
  mkBadge,
  mkButton,
  mkCallout,
  mkEl,
  mkStateCard,
  renderFormDrawer,
  renderHistoryDrawer,
} from './automations_drawer.js';
import {
  type AutomationDraft,
  type AutomationRecord,
  type AutomationRunRecord,
  type AutomationStatusFilter,
  type AutomationValidationError,
  buildAutomationDraft,
  classifyDoMode,
  classifyWhenMode,
  countAutomations,
  filterAutomations,
  projectAutomationTags,
  runVerdictSummary,
  sortAutomations,
  sourceLabel,
  sourceTone,
  summarizeSource,
  validateAndBuildAutomation,
  withAutomationEnabled,
} from './automations_model.js';
import type { AutomationsWidgetHost } from './index.js';

export interface AutomationsViewHandle {
  refresh(): Promise<void>;
  dispose(): void;
}

type DrawerState =
  | { readonly kind: 'closed' }
  | { readonly kind: 'history'; readonly nodeId: string }
  | {
      readonly kind: 'create';
      readonly draft: AutomationDraft;
      errors: readonly AutomationValidationError[];
      bannerError: string | null;
      conflict: boolean;
      saving: boolean;
    }
  | {
      readonly kind: 'edit';
      readonly nodeId: string;
      base: AutomationRecord;
      readonly draft: AutomationDraft;
      errors: readonly AutomationValidationError[];
      bannerError: string | null;
      conflict: boolean;
      saving: boolean;
    };

const SSE_DEBOUNCE_MS = 25;

function parseRouteParams(obj: Record<string, unknown> | null | undefined): {
  readonly view: string | null;
  readonly status: AutomationStatusFilter;
  readonly query: string;
  readonly automation: string;
} {
  const view = obj && typeof obj['view'] === 'string' ? obj['view'] : null;
  const st = obj && typeof obj['status'] === 'string' ? obj['status'] : 'all';
  const status: AutomationStatusFilter = st === 'enabled' || st === 'paused' ? st : 'all';
  const query = obj && typeof obj['q'] === 'string' ? obj['q'] : '';
  const automation = obj && typeof obj['automation'] === 'string' ? obj['automation'].trim() : '';
  return { view, status, query, automation };
}

function readInitialParams(ctx: WidgetContext): {
  readonly status: AutomationStatusFilter;
  readonly query: string;
  readonly automation: string;
} {
  const raw = (ctx as unknown as { readonly params?: unknown }).params;
  const obj =
    raw && typeof raw === 'object' && 'peek' in raw && typeof (raw as { peek?: unknown }).peek === 'function'
      ? ((raw as { peek: () => unknown }).peek() as Record<string, unknown> | null)
      : (raw as Record<string, unknown> | null);
  return parseRouteParams(obj);
}

function errorMessage(err: unknown, fallback: string): string {
  return err instanceof Error && err.message ? err.message : fallback;
}

export function mountAutomationsView(
  root: HTMLElement,
  ctx: WidgetContext,
  host: AutomationsWidgetHost = {},
): AutomationsViewHandle {
  const doc = root.ownerDocument;
  const ac = new AbortController();
  const onParentAbort = (): void => dispose();
  ctx.signal.addEventListener('abort', onParentAbort, { once: true });
  host.signal?.addEventListener('abort', onParentAbort, { once: true });

  const now = (): number => (host.now ? host.now() : Date.now());
  const toasts = createWorkingToasts(doc, ac.signal, host.notify);
  const askConfirm = host.confirm ?? confirmGate;

  const resolveOwner = (): string => {
    const vp = host.viewerPrincipal?.trim();
    if (vp) return vp;
    const user = host.getViewerUserName?.()?.trim();
    return user ? (user.includes(':') ? user : `human:${user}`) : '';
  };

  const apiOpts = (): AutomationsApiOptions => {
    const storeId = host.storeId?.trim() || host.getStoreId?.()?.trim();
    const owner = resolveOwner();
    return {
      ...(host.client ? { client: host.client } : {}),
      ...(host.fetch ? { fetch: host.fetch } : {}),
      ...(host.openSse ? { openSse: host.openSse } : {}),
      ...(host.subscribeStoreDelta ? { subscribeStoreDelta: host.subscribeStoreDelta } : {}),
      ...(storeId ? { storeId } : {}),
      ...(host.storeBaseUrl !== undefined ? { storeBaseUrl: host.storeBaseUrl } : {}),
      ...(host.tenantId ? { tenantId: host.tenantId } : {}),
      ...(owner ? { owner } : {}),
      ...(host.limit !== undefined ? { limit: host.limit } : {}),
      ...(host.runsLimit !== undefined ? { runsLimit: host.runsLimit } : {}),
      now,
    };
  };

  const init = readInitialParams(ctx);
  let automations: AutomationRecord[] = [];
  let latestRuns = new Map<string, AutomationRunRecord>();
  let loaded = false;
  let loading = true;
  let loadError: { readonly message: string; readonly offline: boolean } | null = null;
  let asOfSeq: number | null = null;
  let sseConnected = false;
  let statusFilter: AutomationStatusFilter = init.status;
  let searchQuery = init.query;
  let pendingInitialOpen = init.automation;

  let drawerState: DrawerState = { kind: 'closed' };
  let runsNodeId: string | null = null;
  let runsList: AutomationRunRecord[] = [];
  let runsLoading = false;
  let runsError: string | null = null;
  let runsAc: AbortController | null = null;
  let syncingDrawer = false;

  const togglingIds = new Set<string>();
  const runningIds = new Set<string>();
  const deletingIds = new Set<string>();

  let refreshInFlight: Promise<void> | null = null;
  let refreshQueued = false;
  let debounceTimer: ReturnType<typeof setTimeout> | null = null;
  let unsubSse: (() => void) | null = null;
  let unsubParams: (() => void) | null = null;
  let disposed = false;

  const navigate = (next: Record<string, unknown>, replace = false): void => {
    if (host.navigate) {
      host.navigate(next, { replace });
    } else if (typeof (ctx as { readonly dispatch?: unknown }).dispatch === 'function') {
      void ctx.dispatch('workbench.navigate', replace ? { ...next, replace: true } : next);
    }
  };
  const syncFilterUrl = (): void => {
    navigate({ view: 'automations', q: searchQuery || null, status: statusFilter }, true);
  };

  // ── Static DOM shell ──────────────────────────────────────────────────────
  const shell = mkEl(doc, 'div', 'auto-root');
  shell.dataset['view'] = 'automations';

  const pane = mkEl(doc, 'div', 'auto-pane');

  const header = mkEl(doc, 'header', 'auto-header');
  const headerStart = mkEl(doc, 'div', 'auto-header-start');
  const titleEl = mkEl(doc, 'h1', 'auto-title auto-sr-only', 'Automations');
  const countEl = mkEl(doc, 'span', 'auto-summary');
  countEl.dataset['part'] = 'summary-count';
  const freshnessEl = mkEl(doc, 'span', 'auto-freshness');
  freshnessEl.dataset['part'] = 'freshness';
  headerStart.append(titleEl, countEl, freshnessEl);

  const headerEnd = mkEl(doc, 'div', 'auto-header-end');
  const refreshBtn = mkButton(doc, 'Refresh', {
    variant: 'ghost',
    action: 'refresh',
    cls: 'auto-refresh-btn',
    onPress: () => { void refresh(); },
  });
  const newBtn = mkButton(doc, 'New automation', {
    variant: 'primary',
    action: 'new-automation',
    onPress: () => openCreateDrawer(),
  });
  headerEnd.append(refreshBtn, newBtn);
  header.append(headerStart, headerEnd);

  const toolbar = mkEl(doc, 'div', 'auto-toolbar');
  const chipsWrap = mkEl(doc, 'div', 'auto-status-chips');
  chipsWrap.dataset['part'] = 'status-chips';
  const filterBox = doc.createElement('imp-filter-box') as ImpFilterBox;
  filterBox.className = 'auto-filter';
  filterBox.setAttribute('size', 'sm');
  filterBox.setAttribute('open', '');
  filterBox.setAttribute('placeholder', 'Filter by title, source, or mode');
  filterBox.setAttribute('aria-label', 'Filter automations');
  if (searchQuery) {
    filterBox.setAttribute('value', searchQuery);
    filterBox.value = searchQuery;
  }
  const onFilterValue = (next: string): void => {
    if (next === searchQuery) return;
    searchQuery = next;
    syncFilterUrl();
    renderList();
  };
  filterBox.addEventListener('imp-input', (ev) => {
    const v = (ev as CustomEvent<FilterBoxQueryDetail>).detail?.value;
    onFilterValue(typeof v === 'string' ? v : filterBox.value);
  }, { signal: ac.signal });
  filterBox.addEventListener('imp-clear', () => onFilterValue(''), { signal: ac.signal });
  filterBox.addEventListener('imp-close', (ev) => ev.preventDefault(), { signal: ac.signal });
  toolbar.append(chipsWrap, filterBox);

  const bannerWrap = mkEl(doc, 'div', 'auto-banners');
  const scroll = doc.createElement('imp-scroll');
  scroll.className = 'auto-scroll';
  scroll.setAttribute('axis', 'y');
  const content = mkEl(doc, 'div', 'auto-content');
  scroll.append(content);

  pane.append(header, toolbar, bannerWrap, scroll);

  // Drawer lives outside `.auto-pane` (which has `container-type: inline-size`)
  // so `position: fixed` spans the full viewport without container clipping.
  const drawer = doc.createElement('imp-drawer') as ImpDrawer;
  drawer.className = 'auto-drawer';
  drawer.dataset['part'] = 'automation-drawer';
  drawer.side = 'end';
  drawer.size = 'lg';
  drawer.modal = true;
  drawer.dismissible = true;
  drawer.hidden = true;
  const drawerBody = mkEl(doc, 'div', 'auto-drawer-body');
  const drawerFooter = mkEl(doc, 'div', 'auto-drawer-footer');
  drawerFooter.dataset['slot'] = 'footer';
  drawerFooter.hidden = true;
  drawer.append(drawerBody, drawerFooter);
  drawer.addEventListener('imp-close', (ev) => {
    if (ev.target !== drawer || syncingDrawer) return;
    if (drawerState.kind !== 'closed') {
      drawerState = { kind: 'closed' };
      drawer.dataset['mode'] = 'closed';
      runsAc?.abort();
      runsAc = null;
      renderList();
    }
  }, { signal: ac.signal });

  shell.append(pane, drawer);
  root.replaceChildren(shell);

  // ── Rendering ─────────────────────────────────────────────────────────────
  function findRecord(nodeId: string): AutomationRecord | undefined {
    return automations.find((r) => r.nodeId === nodeId);
  }

  /** In the Workbench, the top bar owns Refresh; the in-page button is for standalone mounts. */
  let refreshSig = '';
  function syncRefreshAction(): void {
    const inShell = Boolean(root.closest?.('[data-widget="workbench.shell"]'));
    refreshBtn.hidden = inShell;
    const next = inShell ? String(loading) : '';
    if (next === refreshSig) return;
    refreshSig = next;
    if (!inShell) return;
    const label = loading ? 'Refreshing automations…' : 'Refresh automations';
    shell.dispatchEvent(new CustomEvent('imp-workbench-view-actions', {
      bubbles: true,
      detail: {
        view: 'automations',
        signal: ac.signal,
        actions: [{
          id: 'refresh', role: 'refresh', icon: 'refresh-cw', action: 'refresh-automations',
          ariaLabel: label, title: label, loading, onActivate: () => { void refresh(); },
        }],
        tabs: null,
      },
    }));
  }

  function renderHeaderAndChips(): void {
    syncRefreshAction();
    const counts = countAutomations(automations);
    countEl.textContent = loaded
      ? `${formatCount(counts.enabled)} enabled · ${formatCount(counts.total)} total`
      : loading ? 'Loading…' : 'Not loaded';
    const livePart = sseConnected ? 'Live' : '';
    freshnessEl.textContent = livePart;
    freshnessEl.title = asOfSeq !== null ? `Store sequence ${formatCount(asOfSeq)}` : '';
    freshnessEl.dataset['live'] = sseConnected ? 'true' : 'false';

    const specs: ReadonlyArray<readonly [AutomationStatusFilter, string, number]> = [
      ['all', 'All', counts.total],
      ['enabled', 'Enabled', counts.enabled],
      ['paused', 'Paused', counts.paused],
    ];
    const chips = specs.map(([id, label, n]) => {
      const chip = doc.createElement('imp-chip') as ImpChip;
      chip.setAttribute('size', 'sm');
      chip.setAttribute('value', id);
      chip.dataset['status'] = id;
      const active = statusFilter === id;
      if (active) {
        chip.setAttribute('selected', '');
        chip.setAttribute('tone', 'accent');
      }
      chip.textContent = loaded ? `${label} ${formatCount(n)}` : label;
      chip.addEventListener('imp-change', () => {
        if (statusFilter !== id) {
          statusFilter = id;
          syncFilterUrl();
          renderHeaderAndChips();
          renderList();
        } else {
          // Keep single-select status chip visually selected.
          chip.setAttribute('selected', '');
        }
      });
      return chip;
    });
    chipsWrap.replaceChildren(...chips);

    if (loaded && loadError) {
      bannerWrap.replaceChildren(
        mkCallout(
          doc,
          loadError.offline ? 'warning' : 'danger',
          loadError.offline ? 'Store offline' : 'Refresh failed',
          `${loadError.message} Showing last loaded rules.`,
          mkButton(doc, 'Retry', {
            variant: 'secondary',
            action: 'retry-load',
            onPress: () => { void refresh(); },
          }),
        ),
      );
    } else {
      bannerWrap.replaceChildren();
    }
  }

  function renderRow(record: AutomationRecord, nowMs: number): HTMLElement {
    const b = record.body;
    const lastRun = latestRuns.get(b.id);
    const wm = classifyWhenMode(b.when);
    const dm = classifyDoMode(b.do, (lastRun?.body.children.length ?? 0) > 0);
    const selected =
      (drawerState.kind === 'history' || drawerState.kind === 'edit') &&
      drawerState.nodeId === record.nodeId;
    const isToggling = togglingIds.has(record.nodeId);
    const isRunning = runningIds.has(record.nodeId);
    const isDeleting = deletingIds.has(record.nodeId);

    const row = mkEl(doc, 'div', selected ? 'auto-row is-selected' : 'auto-row');
    row.dataset['part'] = 'automation-row';
    row.dataset['automationId'] = b.id;
    row.dataset['nodeId'] = record.nodeId;
    row.dataset['enabled'] = b.enabled ? 'true' : 'false';
    row.dataset['sourceKind'] = b.source.kind;
    row.dataset['whenKind'] = wm.kind;
    row.dataset['doMode'] = dm.mode;

    const main = mkEl(doc, 'div', 'auto-row-main');

    const titleLine = mkEl(doc, 'div', 'auto-row-title-line');
    const titleBtn = mkEl(doc, 'button', 'auto-row-title', b.title);
    titleBtn.type = 'button';
    titleBtn.dataset['action'] = 'open-history';
    titleBtn.setAttribute('title', `${b.title} — ${summarizeSource(b.source)}`);
    titleBtn.addEventListener('click', () => openHistoryDrawer(record.nodeId));
    titleLine.append(titleBtn);

    const statusBadge = mkBadge(doc, b.enabled ? 'Enabled' : 'Paused', {
      tone: b.enabled ? 'ok' : 'neutral',
      dot: true,
      part: 'status-badge',
      cls: 'auto-status-badge',
    });

    const badges = mkEl(doc, 'div', 'auto-row-badges');
    badges.append(
      mkBadge(doc, sourceLabel(b.source.kind), {
        variant: 'outline',
        tone: sourceTone(b.source.kind),
        part: 'source-badge',
        title: summarizeSource(b.source),
      }),
      mkBadge(doc, `when: ${wm.label}`, {
        tone: wm.tone,
        part: 'when-badge',
        cls: 'auto-mode-badge',
      }),
      mkBadge(doc, `do: ${dm.label}`, {
        tone: dm.tone,
        part: 'do-badge',
        cls: 'auto-mode-badge',
      }),
    );
    if (b.guardrails.one_shot) {
      badges.append(
        mkBadge(doc, 'One-shot', {
          variant: 'outline',
          part: 'one-shot-badge',
          title: 'Auto-pauses after first successful do run',
        }),
      );
    }

    const lastEl = mkEl(doc, 'div', 'auto-row-last');
    lastEl.dataset['part'] = 'last-run';
    if (lastRun) {
      const verdict = runVerdictSummary(lastRun);
      const ts = lastRun.body.finished_at_ms || lastRun.body.started_at_ms;
      const vSpan = mkEl(doc, 'span', `auto-verdict is-${verdict.tone}`, verdict.label);
      const tSpan = mkEl(doc, 'time', 'auto-last-time', formatRelativeTime(ts, { now: nowMs }));
      tSpan.setAttribute('datetime', formatDate(ts, { style: 'iso' }));
      const reason = lastRun.body.when_verdict?.reason;
      lastEl.setAttribute(
        'title',
        [verdict.label, formatDate(ts, { style: 'iso' }), reason ?? ''].filter(Boolean).join(' — '),
      );
      lastEl.append(vSpan, mkEl(doc, 'span', 'auto-sep', '·'), tSpan);
    } else {
      lastEl.append(mkEl(doc, 'span', 'auto-last-empty', MISSING_VALUE));
      lastEl.setAttribute('title', 'No runs recorded yet');
    }

    main.append(titleLine, badges, statusBadge, lastEl);

    // Clicking non-interactive space in the row opens run history (2nd tap closes).
    main.addEventListener('click', (ev) => {
      if (ev.target === titleBtn) return;
      if (drawerState.kind === 'history' && drawerState.nodeId === record.nodeId) {
        closeDrawer();
      } else {
        openHistoryDrawer(record.nodeId);
      }
    });

    const actions = mkEl(doc, 'div', 'auto-row-actions');
    actions.append(
      mkButton(doc, 'Run now', {
        variant: 'ghost',
        action: 'run-now',
        cls: 'auto-act-secondary',
        loading: isRunning,
        disabled: isDeleting,
        ariaLabel: `Run now: ${b.title}`,
        onPress: () => { void handleRunNow(record.nodeId); },
      }),
      mkButton(doc, b.enabled ? 'Pause' : 'Resume', {
        variant: 'ghost',
        action: 'toggle-enabled',
        cls: 'auto-act-toggle',
        disabled: isToggling || isDeleting,
        ariaLabel: `${b.enabled ? 'Pause' : 'Resume'}: ${b.title}`,
        onPress: () => { void handleToggleEnabled(record.nodeId); },
      }),
      mkButton(doc, 'Edit', {
        variant: 'ghost',
        action: 'edit',
        cls: 'auto-act-secondary',
        disabled: isDeleting,
        ariaLabel: `Edit: ${b.title}`,
        onPress: () => openEditDrawer(record.nodeId),
      }),
      mkButton(doc, 'Delete', {
        variant: 'ghost',
        tone: 'danger',
        action: 'delete',
        cls: 'auto-act-secondary',
        loading: isDeleting,
        ariaLabel: `Delete: ${b.title}`,
        onPress: () => { void handleDelete(record.nodeId); },
      }),
    );

    row.append(main, actions);
    return row;
  }

  function renderList(): void {
    if (!loaded && loading) {
      const box = mkEl(doc, 'div', 'auto-loading');
      box.dataset['part'] = 'loading';
      box.setAttribute('aria-busy', 'true');
      for (let i = 0; i < 4; i += 1) {
        const sk = doc.createElement('imp-skeleton');
        sk.setAttribute('variant', 'rect');
        sk.setAttribute('aria-hidden', 'true');
        box.append(sk);
      }
      box.append(mkEl(doc, 'p', 'auto-sr-only', 'Loading automations…'));
      content.replaceChildren(box);
      return;
    }

    if (!loaded && loadError) {
      content.replaceChildren(
        mkStateCard(
          doc,
          loadError.offline ? 'offline' : 'error',
          loadError.offline ? 'Cannot reach Store' : 'Could not load automations',
          loadError.message,
          {
            action: mkButton(doc, 'Retry', {
              variant: 'secondary',
              action: 'retry-load',
              onPress: () => { void refresh(); },
            }),
          },
        ),
      );
      return;
    }

    if (automations.length === 0) {
      content.replaceChildren(
        mkStateCard(
          doc,
          'empty',
          'No automations yet',
          'Create a rule with a Program or Agent trigger, or ask Chat to add one. Rules sync live from the Store.',
          {
            icon: 'hourglass',
            action: mkButton(doc, 'New automation', {
              variant: 'secondary',
              action: 'empty-new-automation',
              onPress: () => openCreateDrawer(),
            }),
          },
        ),
      );
      return;
    }

    const visible = filterAutomations(automations, { status: statusFilter, query: searchQuery });
    if (visible.length === 0) {
      content.replaceChildren(
        mkStateCard(
          doc,
          'empty',
          'No matching automations',
          'Adjust or clear the active status and search filters to see all rules.',
          {
            icon: 'filter',
            action: mkButton(doc, 'Clear filters', {
              variant: 'secondary',
              action: 'clear-filters',
              onPress: () => {
                statusFilter = 'all';
                searchQuery = '';
                filterBox.value = '';
                syncFilterUrl();
                renderHeaderAndChips();
                renderList();
              },
            }),
          },
        ),
      );
      return;
    }

    const nowMs = now();
    const list = mkEl(doc, 'div', 'auto-list');
    list.dataset['part'] = 'automation-list';
    for (const rec of visible) list.append(renderRow(rec, nowMs));
    content.replaceChildren(list);
  }

  function setDrawerOpen(open: boolean): void {
    syncingDrawer = true;
    try {
      if (open) {
        if (!drawer.open) drawer.show();
      } else if (drawer.open) {
        drawer.close('programmatic');
      }
    } finally {
      syncingDrawer = false;
    }
  }

  function renderDrawer(): void {
    if (drawerState.kind === 'closed') {
      drawer.dataset['mode'] = 'closed';
      setDrawerOpen(false);
      return;
    }
    if (drawerState.kind === 'history') {
      const rec = findRecord(drawerState.nodeId);
      if (!rec) {
        drawerState = { kind: 'closed' };
        drawer.dataset['mode'] = 'closed';
        setDrawerOpen(false);
        return;
      }
      drawer.dataset['mode'] = 'history';
      drawer.title = rec.body.title;
      renderHistoryDrawer(doc, drawerBody, drawerFooter, {
        record: rec,
        runs: runsNodeId === rec.nodeId ? runsList : [],
        loading: runsNodeId === rec.nodeId && runsLoading,
        error: runsNodeId === rec.nodeId ? runsError : null,
        running: runningIds.has(rec.nodeId),
        toggling: togglingIds.has(rec.nodeId),
        deleting: deletingIds.has(rec.nodeId),
        nowMs: now(),
        onRunNow: () => { void handleRunNow(rec.nodeId); },
        onToggleEnabled: () => { void handleToggleEnabled(rec.nodeId); },
        onEdit: () => openEditDrawer(rec.nodeId),
        onDelete: () => { void handleDelete(rec.nodeId); },
        onRetryRuns: () => { void loadRuns(rec.nodeId); },
      });
      setDrawerOpen(true);
      return;
    }

    const formState = drawerState;
    const isCreate = formState.kind === 'create';
    drawer.dataset['mode'] = isCreate ? 'create' : 'edit';
    drawer.title =
      formState.kind === 'create' ? 'New automation' : `Edit ${formState.base.body.title}`;
    const editNodeId = formState.kind === 'edit' ? formState.nodeId : null;
    renderFormDrawer(doc, drawerBody, drawerFooter, {
      mode: isCreate ? 'create' : 'edit',
      draft: drawerState.draft,
      errors: drawerState.errors,
      bannerError: drawerState.bannerError,
      conflict: drawerState.conflict,
      saving: drawerState.saving,
      onSubmit: () => { void handleSubmitForm(); },
      onCancel: () => {
        if (editNodeId && findRecord(editNodeId)) openHistoryDrawer(editNodeId);
        else closeDrawer();
      },
      ...(editNodeId
        ? {
            onReloadLatest: () => {
              const latest = findRecord(editNodeId);
              if (latest) openEditDrawer(editNodeId);
              else closeDrawer();
            },
          }
        : {}),
    });
    setDrawerOpen(true);
  }

  // ── Drawer transitions & data loading ─────────────────────────────────────
  function closeDrawer(): void {
    drawerState = { kind: 'closed' };
    runsAc?.abort();
    runsAc = null;
    renderDrawer();
    renderList();
  }

  function openCreateDrawer(): void {
    runsAc?.abort();
    runsAc = null;
    drawerState = {
      kind: 'create',
      draft: buildAutomationDraft(),
      errors: [],
      bannerError: null,
      conflict: false,
      saving: false,
    };
    renderDrawer();
    renderList();
  }

  function openEditDrawer(nodeId: string): void {
    const rec = findRecord(nodeId);
    if (!rec) return;
    runsAc?.abort();
    runsAc = null;
    drawerState = {
      kind: 'edit',
      nodeId,
      base: rec,
      draft: buildAutomationDraft(rec),
      errors: [],
      bannerError: null,
      conflict: false,
      saving: false,
    };
    renderDrawer();
    renderList();
  }

  function openHistoryDrawer(nodeId: string): void {
    const rec = findRecord(nodeId);
    if (!rec) return;
    drawerState = { kind: 'history', nodeId };
    if (runsNodeId !== nodeId) {
      runsNodeId = nodeId;
      runsList = [];
      runsError = null;
    }
    runsLoading = true;
    renderDrawer();
    renderList();
    void loadRuns(nodeId);
  }

  async function loadRuns(nodeId: string): Promise<void> {
    if (disposed) return;
    runsAc?.abort();
    const localAc = new AbortController();
    runsAc = localAc;
    const onRootAbort = (): void => localAc.abort();
    ac.signal.addEventListener('abort', onRootAbort, { once: true });
    runsNodeId = nodeId;
    runsLoading = true;
    runsError = null;
    try {
      const res = await fetchAutomationRuns(apiOpts(), nodeId, localAc.signal);
      if (disposed || localAc.signal.aborted) return;
      runsList = [...res.runs];
      runsLoading = false;
      runsError = null;
      if (res.asOfSeq !== null) {
        asOfSeq = asOfSeq === null ? res.asOfSeq : Math.max(asOfSeq, res.asOfSeq);
      }
      const rec = findRecord(nodeId);
      const newest = runsList[0];
      if (rec && newest) {
        latestRuns.set(rec.body.id, newest);
        renderList();
      }
      if (drawerState.kind === 'history' && drawerState.nodeId === nodeId) {
        renderDrawer();
      }
    } catch (err) {
      if (disposed || localAc.signal.aborted) return;
      runsLoading = false;
      runsError = errorMessage(err, 'Failed to read automation runs.');
      if (drawerState.kind === 'history' && drawerState.nodeId === nodeId) {
        renderDrawer();
      }
    } finally {
      ac.signal.removeEventListener('abort', onRootAbort);
      if (runsAc === localAc) runsAc = null;
    }
  }

  async function refresh(): Promise<void> {
    if (disposed) return;
    if (refreshInFlight) {
      refreshQueued = true;
      return refreshInFlight;
    }
    const run = (async (): Promise<void> => {
      loading = true;
      syncRefreshAction();
      try {
        const snap = await fetchAutomationsSnapshot(apiOpts(), ac.signal);
        if (disposed || ac.signal.aborted) return;
        // Preserve in-flight optimistic toggles until their commit settles.
        const nextList = [...snap.automations];
        if (togglingIds.size > 0) {
          for (let i = 0; i < nextList.length; i += 1) {
            const cur = nextList[i]!;
            if (togglingIds.has(cur.nodeId)) {
              const opt = findRecord(cur.nodeId);
              if (opt) nextList[i] = opt;
            }
          }
        }
        automations = sortAutomations(nextList);
        latestRuns = new Map(snap.latestRuns);
        if (snap.asOfSeq !== null) {
          asOfSeq = asOfSeq === null ? snap.asOfSeq : Math.max(asOfSeq, snap.asOfSeq);
        }
        loaded = true;
        loadError = null;
        renderHeaderAndChips();
        renderList();

        if (pendingInitialOpen) {
          const want = pendingInitialOpen;
          pendingInitialOpen = '';
          const match = automations.find((r) => r.body.id === want || r.nodeId === want);
          if (match) openHistoryDrawer(match.nodeId);
        } else if (drawerState.kind === 'history') {
          const openId = drawerState.nodeId;
          if (!findRecord(openId)) {
            closeDrawer();
            toasts.emit({ title: 'Automation was deleted', tone: 'info' });
          } else {
            renderDrawer();
            void loadRuns(openId);
          }
        }
        // Intentionally do NOT re-render an open create/edit form on SSE so
        // unsaved user drafts and focus are never clobbered.
      } catch (err) {
        if (disposed || ac.signal.aborted) return;
        const offline = err instanceof AutomationsApiError && err.offline;
        loadError = { message: errorMessage(err, 'Store request failed.'), offline };
        loading = false;
        renderHeaderAndChips();
        renderList();
      } finally {
        loading = false;
        refreshInFlight = null;
        if (!disposed) syncRefreshAction();
        if (refreshQueued && !disposed) {
          refreshQueued = false;
          void refresh();
        }
      }
    })();
    refreshInFlight = run;
    return run;
  }

  function scheduleRefresh(): void {
    if (disposed || debounceTimer !== null) return;
    debounceTimer = setTimeout(() => {
      debounceTimer = null;
      void refresh();
    }, SSE_DEBOUNCE_MS);
  }

  // ── Mutations ─────────────────────────────────────────────────────────────
  async function handleToggleEnabled(nodeId: string): Promise<void> {
    const prev = findRecord(nodeId);
    if (!prev || togglingIds.has(nodeId) || deletingIds.has(nodeId)) return;
    const nextEnabled = !prev.body.enabled;
    const nowMs = now();
    const optimisticBody = withAutomationEnabled(prev.body, nextEnabled, nowMs);
    const optimistic: AutomationRecord = {
      ...prev,
      tags: projectAutomationTags(optimisticBody, prev.tenantId, nextEnabled ? 'enabled' : 'paused'),
      updatedAt: nowMs,
      body: optimisticBody,
    };

    // 0 ms optimistic update.
    togglingIds.add(nodeId);
    automations = automations.map((r) => (r.nodeId === nodeId ? optimistic : r));
    renderHeaderAndChips();
    renderList();
    if (drawerState.kind === 'history' && drawerState.nodeId === nodeId) renderDrawer();

    try {
      const out = await setAutomationEnabled(apiOpts(), prev, nextEnabled, ac.signal);
      if (disposed || ac.signal.aborted) return;
      togglingIds.delete(nodeId);
      const saved = out.record ?? { ...optimistic, version: out.version };
      automations = automations.map((r) => (r.nodeId === nodeId ? saved : r));
      if (out.headSeq > 0) asOfSeq = asOfSeq === null ? out.headSeq : Math.max(asOfSeq, out.headSeq);
      renderHeaderAndChips();
      renderList();
      if (drawerState.kind === 'history' && drawerState.nodeId === nodeId) renderDrawer();
      const verb = nextEnabled ? 'Resumed' : 'Paused';
      announce(`${verb} ${prev.body.title}`);
      toasts.emit({
        title: `${verb} "${prev.body.title}"`,
        tone: 'ok',
        undo: () => handleToggleEnabled(nodeId),
      });
    } catch (err) {
      if (disposed || ac.signal.aborted) return;
      // Roll back immediately on failure or 409 CAS conflict.
      togglingIds.delete(nodeId);
      automations = automations.map((r) => (r.nodeId === nodeId ? prev : r));
      renderHeaderAndChips();
      renderList();
      if (drawerState.kind === 'history' && drawerState.nodeId === nodeId) renderDrawer();
      const isConflict = err instanceof AutomationsApiError && err.conflict;
      toasts.emit({
        title: isConflict
          ? 'Automation changed elsewhere'
          : `Could not ${nextEnabled ? 'resume' : 'pause'} automation`,
        description: errorMessage(err, 'Change was rolled back.'),
        tone: 'danger',
      });
      if (isConflict) void refresh();
    }
  }

  async function handleRunNow(nodeId: string): Promise<void> {
    const rec = findRecord(nodeId);
    if (!rec || runningIds.has(nodeId) || deletingIds.has(nodeId)) return;
    runningIds.add(nodeId);
    renderList();
    if (drawerState.kind === 'history' && drawerState.nodeId === nodeId) renderDrawer();
    const working = toasts.open(`Queuing "${rec.body.title}"…`);
    try {
      const out = await triggerAutomationRunNow(
        apiOpts(),
        { id: rec.body.id, tenantId: rec.tenantId, event: {}, skipWhen: false },
        ac.signal,
      );
      if (disposed || ac.signal.aborted) return;
      runningIds.delete(nodeId);
      if (out.headSeq > 0) asOfSeq = asOfSeq === null ? out.headSeq : Math.max(asOfSeq, out.headSeq);
      toasts.settle(working, {
        title: `Run queued for "${rec.body.title}"`,
        description: out.commandId,
        tone: 'ok',
      });
      announce(`Run queued for ${rec.body.title}`);
      renderHeaderAndChips();
      renderList();
      if (drawerState.kind === 'history' && drawerState.nodeId === nodeId) {
        renderDrawer();
        void loadRuns(nodeId);
      }
    } catch (err) {
      if (disposed || ac.signal.aborted) return;
      runningIds.delete(nodeId);
      toasts.settle(working, {
        title: 'Could not queue run',
        description: errorMessage(err, 'Store commit failed.'),
        tone: 'danger',
      });
      renderList();
      if (drawerState.kind === 'history' && drawerState.nodeId === nodeId) renderDrawer();
    }
  }

  async function handleDelete(nodeId: string): Promise<void> {
    const rec = findRecord(nodeId);
    if (!rec || deletingIds.has(nodeId) || togglingIds.has(nodeId)) return;
    const safeTitle = escapeApprovalText(rec.body.title);
    const ok = await askConfirm({
      title: 'Delete automation?',
      description: `Delete "${safeTitle}"? Automatic triggers stop immediately. Historical run records stay in the Store for audit.`,
      confirmLabel: 'Delete',
      cancelLabel: 'Cancel',
      tone: 'danger',
      reversibility: 'one-way',
      ...(host.confirmGuardMs !== undefined ? { guardMs: host.confirmGuardMs } : {}),
      signal: ac.signal,
      ...(doc.body ? { host: doc.body } : {}),
    });
    if (!ok || disposed || ac.signal.aborted) return;

    const current = findRecord(nodeId) ?? rec;
    deletingIds.add(nodeId);
    renderList();
    if (drawerState.kind === 'history' && drawerState.nodeId === nodeId) renderDrawer();
    try {
      const out = await deleteAutomation(apiOpts(), current, ac.signal);
      if (disposed || ac.signal.aborted) return;
      deletingIds.delete(nodeId);
      automations = automations.filter((r) => r.nodeId !== nodeId);
      if (out.headSeq > 0) asOfSeq = asOfSeq === null ? out.headSeq : Math.max(asOfSeq, out.headSeq);
      if (
        (drawerState.kind === 'history' || drawerState.kind === 'edit') &&
        drawerState.nodeId === nodeId
      ) {
        drawerState = { kind: 'closed' };
        runsAc?.abort();
        runsAc = null;
        renderDrawer();
      }
      renderHeaderAndChips();
      renderList();
      announce(`Deleted ${current.body.title}`);
      toasts.emit({ title: `Deleted "${current.body.title}"`, tone: 'ok' });
    } catch (err) {
      if (disposed || ac.signal.aborted) return;
      deletingIds.delete(nodeId);
      renderList();
      if (drawerState.kind === 'history' && drawerState.nodeId === nodeId) renderDrawer();
      const isConflict = err instanceof AutomationsApiError && err.conflict;
      toasts.emit({
        title: isConflict ? 'Automation changed elsewhere' : 'Could not delete automation',
        description: errorMessage(err, 'Store commit failed.'),
        tone: 'danger',
      });
      if (isConflict) void refresh();
    }
  }

  async function handleSubmitForm(): Promise<void> {
    if (drawerState.kind !== 'create' && drawerState.kind !== 'edit') return;
    if (drawerState.saving) return;
    const state = drawerState;
    const built = validateAndBuildAutomation(state.draft, {
      ...(state.kind === 'edit' ? { existing: state.base } : {}),
      nowMs: now(),
    });
    if (!built.ok) {
      state.errors = built.errors;
      state.bannerError = null;
      state.conflict = false;
      renderDrawer();
      return;
    }

    state.errors = [];
    state.bannerError = null;
    state.conflict = false;
    state.saving = true;
    renderDrawer();

    try {
      const out =
        state.kind === 'create'
          ? await createAutomation(apiOpts(), built.body, ac.signal)
          : await updateAutomation(apiOpts(), state.base, built.body, ac.signal);
      if (disposed || ac.signal.aborted) return;
      state.saving = false;
      if (out.headSeq > 0) asOfSeq = asOfSeq === null ? out.headSeq : Math.max(asOfSeq, out.headSeq);
      if (out.record) {
        const saved = out.record;
        const exists = automations.some((r) => r.nodeId === saved.nodeId);
        automations = sortAutomations(
          exists
            ? automations.map((r) => (r.nodeId === saved.nodeId ? saved : r))
            : [saved, ...automations],
        );
      }
      loaded = true;
      const verb = state.kind === 'create' ? 'Created' : 'Saved';
      announce(`${verb} ${built.body.title}`);
      toasts.emit({ title: `${verb} "${built.body.title}"`, tone: 'ok' });
      drawerState = { kind: 'closed' };
      renderHeaderAndChips();
      renderDrawer();
      renderList();
    } catch (err) {
      if (disposed || ac.signal.aborted) return;
      state.saving = false;
      const isConflict = err instanceof AutomationsApiError && err.conflict;
      state.conflict = isConflict;
      state.bannerError = isConflict
        ? 'A newer version exists in the Store. Your draft is preserved; reload the latest version before saving.'
        : errorMessage(err, 'Store commit failed.');
      if (drawerState === state) renderDrawer();
      if (isConflict) void refresh();
    }
  }

  function dispose(): void {
    if (disposed) return;
    disposed = true;
    ctx.signal.removeEventListener('abort', onParentAbort);
    host.signal?.removeEventListener('abort', onParentAbort);
    if (debounceTimer !== null) {
      clearTimeout(debounceTimer);
      debounceTimer = null;
    }
    runsAc?.abort();
    runsAc = null;
    unsubSse?.();
    unsubSse = null;
    unsubParams?.();
    unsubParams = null;
    toasts.clear();
    if (drawer.open) {
      syncingDrawer = true;
      try { drawer.close('programmatic', undefined, { restoreFocus: false }); } catch { /* noop */ }
      syncingDrawer = false;
    }
    ac.abort();
    shell.remove();
  }

  // ── Initial mount & live SSE subscription ─────────────────────────────────
  const rawParams = (ctx as unknown as { readonly params?: { readonly subscribe?: (fn: (p: Record<string, unknown>) => void) => () => void } }).params;
  if (rawParams && typeof rawParams.subscribe === 'function') {
    unsubParams = rawParams.subscribe((next) => {
      if (disposed || ac.signal.aborted) return;
      const parsed = parseRouteParams(next);
      if (parsed.view !== null && parsed.view !== 'automations') return;
      const statusChanged = parsed.status !== statusFilter;
      const queryChanged = parsed.query !== searchQuery;
      if (!statusChanged && !queryChanged) return;
      statusFilter = parsed.status;
      searchQuery = parsed.query;
      if (queryChanged && filterBox.value !== searchQuery) filterBox.value = searchQuery;
      if (statusChanged) renderHeaderAndChips();
      renderList();
    });
  }
  renderHeaderAndChips();
  renderList();
  void refresh().then(() => {
    if (disposed || ac.signal.aborted) return;
    unsubSse = subscribeAutomationEvents(
      apiOpts(),
      {
        sinceSeq: asOfSeq,
        onChange: scheduleRefresh,
        onStatus: (connected) => {
          if (disposed || sseConnected === connected) return;
          sseConnected = connected;
          renderHeaderAndChips();
        },
      },
      ac.signal,
    );
  });

  return { refresh, dispose };
}
