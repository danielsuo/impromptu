// Interactive 5-band Chief of Staff Cockpit (`imp.module@1`, `cos.cockpit`).
// Executive attention surface (distinct from Kanban): direct-Store projection,
// shared `Listening` pill, per-Scope pause indicator, `<imp-confirm-gate>` for
// `one-way` actions, `0 ms` optimistic overlays, and `ProofReceipt` + `UndoHint`.

import '@imp/components/badge';
import '@imp/components/button';
import '@imp/components/callout';
import '@imp/components/chip';
import '@imp/components/scroll';
import '@imp/components/section';
import '@imp/components/state_card';
import '@imp/components/textarea';
import type { BadgeTone, ImpBadge } from '@imp/components/badge';
import type { ButtonVariant, ImpButton } from '@imp/components/button';
import type { CalloutTone, ImpCallout } from '@imp/components/callout';
import type { ImpChip } from '@imp/components/chip';
import { type ConfirmGateOptions, confirmGate } from '@imp/components/confirm_gate';
import {
  type DecisionActionSpec,
  defineDecisionCard,
  renderCanonicalDecisionCard,
} from '@imp/components/decision_card';
import { createListeningPill, syncListeningPill } from '@imp/components/listening_pill';
import { type ImpSection, attachStickySections } from '@imp/components/section';
import type { ImpStateCard, StateCardKind } from '@imp/components/state_card';
import type { ImpTextarea } from '@imp/components/textarea';
import { type ToastOptions, createWorkingToasts } from '@imp/components/toast';
import { mintClientOpId } from '@imp/core/dispatch';
import { announce } from '@imp/core/focus';
import { MISSING_VALUE, escapeApprovalText, formatCount, formatDuration, formatRelativeTime } from '@imp/core/format';
import type { JsonObject } from '@imp/core/idb';
import type { WidgetContext } from '@imp/core/widgets';
import { CosApiError, type CosApiOptions, fetchCosSnapshot, sendCosControl, sendCosDecisionRespond } from './cos_api.js';
import {
  type CosAttentionItem,
  type CosCockpitView,
  type CosCommitmentItem,
  type CosControlAction,
  type CosControlReq,
  type CosControlResp,
  type CosDraftItem,
  type CosLoopRunItem,
  type CosProofReceipt,
  type CosProposalItem,
  type CosRawSnapshot,
  type CosRoutineGroup,
  type CosScopeStatus,
  type CosTriggerItem,
  type LoopRunStatus,
  buildCosControlReq,
  buildUndoControlReq,
  catalogStatusTone,
  emptySnapshot,
  formatBudgetLabel,
  formatDueLabel,
  formatPrincipal,
  formatUpgradeDiffSummary,
  projectCockpit,
  reasonTone,
  runStatusMeta,
  shortDigest,
  trustBadgeMeta,
} from './cos_model.js';

export interface CosWidgetHost extends CosApiOptions {
  readonly signal?: AbortSignal;
  readonly viewerPrincipal?: string;
  readonly getViewerUserName?: () => string | null | undefined;
  readonly initialScope?: string | null;
  readonly initialSnapshot?: CosRawSnapshot;
  readonly offline?: boolean;
  readonly confirm?: (opts: ConfirmGateOptions) => Promise<boolean>;
  readonly confirmGuardMs?: number;
  readonly notify?: (opts: ToastOptions) => void;
  readonly onScopeChange?: (scopeId: string | null) => void;
  readonly onPromoteCommitment?: (item: CosCommitmentItem) => void | Promise<void>;
  readonly onSnooze?: (nodeId: string, untilMs: number) => void | Promise<void>;
  readonly onOpenThread?: (threadId: string, channel?: string) => void;
}

export interface CosCockpitHandle {
  refresh(): Promise<void>;
  setScope(scopeId: string | null): void;
  setOffline(offline: boolean): void;
  dispose(): void;
}

type DraftPromptMode = 'edit' | 'reject';

interface DraftPromptState {
  readonly draftId: string;
  readonly mode: DraftPromptMode;
  text: string;
}

interface BandShell {
  readonly section: ImpSection;
  readonly meta: HTMLSpanElement;
  readonly body: HTMLDivElement;
}

const SNOOZE_3H_MS = 3 * 3_600_000;

const ACTION_LABELS: Readonly<Record<CosControlAction, { readonly working: string; readonly done: string }>> = {
  approve_draft: { working: 'Approving draft…', done: 'Draft approved' },
  reject_draft: { working: 'Rejecting draft…', done: 'Draft rejected' },
  edit_draft: { working: 'Requesting draft edit…', done: 'Draft returned for edit' },
  pause_run: { working: 'Pausing loop…', done: 'Loop paused' },
  resume_run: { working: 'Resuming loop…', done: 'Loop resumed' },
  cancel_run: { working: 'Cancelling loop…', done: 'Loop cancelled' },
  reset_breaker: { working: 'Resetting breaker…', done: 'Breaker reset' },
  kick_run: { working: 'Kicking loop…', done: 'Loop kicked' },
  pause_scope: { working: 'Pausing scope…', done: 'Scope paused' },
  resume_scope: { working: 'Resuming scope…', done: 'Scope resumed' },
};

function mkEl<K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  cls?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const el = doc.createElement(tag);
  if (cls) el.className = cls;
  if (text !== undefined) el.textContent = text;
  return el;
}

function mkBadge(
  doc: Document,
  text: string,
  tone: BadgeTone = 'neutral',
  dot = false,
): ImpBadge {
  const b = doc.createElement('imp-badge') as ImpBadge;
  b.setAttribute('size', 'sm');
  b.setAttribute('variant', 'soft');
  b.setAttribute('tone', tone);
  if (dot) b.setAttribute('dot', '');
  b.textContent = text;
  return b;
}

function mkButton(
  doc: Document,
  label: string,
  opts: {
    readonly variant?: ButtonVariant;
    readonly action?: string;
    readonly disabled?: boolean;
    readonly title?: string;
    readonly ariaExpanded?: boolean;
    readonly onPress: () => void;
  },
): ImpButton {
  const btn = doc.createElement('imp-button') as ImpButton;
  btn.setAttribute('size', 'sm');
  btn.setAttribute('variant', opts.variant ?? 'secondary');
  if (opts.action) btn.dataset['action'] = opts.action;
  if (opts.disabled) btn.setAttribute('disabled', '');
  if (opts.title) btn.setAttribute('title', opts.title);
  if (opts.ariaExpanded !== undefined) {
    btn.setAttribute('aria-expanded', opts.ariaExpanded ? 'true' : 'false');
  }
  btn.textContent = label;
  btn.addEventListener('imp-action', () => {
    if (!btn.hasAttribute('disabled')) opts.onPress();
  });
  return btn;
}

function mkState(
  doc: Document,
  kind: StateCardKind,
  title: string,
  description: string,
  action?: ImpButton,
): ImpStateCard {
  const sc = doc.createElement('imp-state-card') as ImpStateCard;
  sc.setAttribute('kind', kind);
  sc.setAttribute('title', title);
  sc.setAttribute('description', description);
  if (action) {
    const wrap = mkEl(doc, 'div', 'cos-actions');
    wrap.dataset['slot'] = 'actions';
    wrap.appendChild(action);
    sc.appendChild(wrap);
  }
  return sc;
}

function mkCallout(
  doc: Document,
  tone: CalloutTone,
  title: string,
  bodyText: string,
  opts?: {
    readonly dismissible?: boolean;
    readonly onClose?: () => void;
    readonly actions?: readonly HTMLElement[];
    readonly part?: string;
  },
): ImpCallout {
  const c = doc.createElement('imp-callout') as ImpCallout;
  c.setAttribute('tone', tone);
  c.setAttribute('title', title);
  if (opts?.part) c.dataset['part'] = opts.part;
  if (opts?.dismissible) c.setAttribute('dismissible', '');
  if (bodyText || (opts?.actions && opts.actions.length > 0)) {
    const row = mkEl(doc, 'div', 'cos-callout-row');
    if (bodyText) row.appendChild(mkEl(doc, 'span', 'cos-callout-text', bodyText));
    if (opts?.actions && opts.actions.length > 0) {
      // Keep actions inline-start beside the receipt text so the fixed top-end
      // `.imp-toast-region` never occludes Retry/Undo buttons on settle.
      const wrap = mkEl(doc, 'div', 'cos-actions');
      wrap.append(...opts.actions);
      row.appendChild(wrap);
    }
    c.appendChild(row);
  }
  if (opts?.onClose) c.addEventListener('imp-close', opts.onClose);
  return c;
}

function mkBand(
  doc: Document,
  id: string,
  title: string,
  open: boolean,
  extraAction?: HTMLElement,
): BandShell {
  const section = doc.createElement('imp-section') as ImpSection;
  section.className = 'cos-band';
  section.dataset['cosBand'] = id;
  section.setAttribute('title', title);
  section.setAttribute('sticky', '');
  if (open) section.setAttribute('open', '');
  const actions = mkEl(doc, 'div', 'cos-band-actions');
  actions.dataset['slot'] = 'actions';
  const meta = mkEl(doc, 'span', 'cos-band-meta', MISSING_VALUE);
  actions.appendChild(meta);
  if (extraAction) actions.appendChild(extraAction);
  const body = mkEl(doc, 'div', 'cos-band-body');
  section.append(actions, body);
  return { section, meta, body };
}

function mkEmptyLine(doc: Document, text: string): HTMLParagraphElement {
  return mkEl(doc, 'p', 'cos-empty', text);
}

/** Mounts the interactive 5-band CoS Cockpit into `root`. */
export function mountCosCockpit(
  root: HTMLElement,
  ctx: Pick<WidgetContext, 'signal'> & Partial<Pick<WidgetContext, 'dispatch'>>,
  host: CosWidgetHost = {},
): CosCockpitHandle {
  defineDecisionCard();
  const doc = root.ownerDocument;
  const win = doc.defaultView;
  const ac = new AbortController();
  const abort = () => ac.abort();
  ctx.signal.addEventListener('abort', abort, { once: true, signal: ac.signal });
  host.signal?.addEventListener('abort', abort, { once: true, signal: ac.signal });

  const now = host.now ?? Date.now;
  const toasts = createWorkingToasts(doc, ac.signal, host.notify);
  const viewer = (() => {
    if (host.viewerPrincipal !== undefined) return host.viewerPrincipal.trim();
    const raw = (
      doc.querySelector?.('meta[name="imp-viewer-principal"]')?.getAttribute('content')?.trim()
      || host.getViewerUserName?.()?.trim()
      || ''
    );
    if (!raw) return '';
    return raw.includes(':') ? raw : `human:${raw}`;
  })();

  let snapshot: CosRawSnapshot | null = host.initialSnapshot ?? null;
  let loading = snapshot === null;
  let offline =
    host.offline !== undefined
      ? host.offline
      : win?.navigator?.onLine === false;
  let loadError: string | null = null;
  let actionError: string | null = null;
  let scopeFilter: string | null = host.initialScope?.trim() || null;
  let lastReceipt: { readonly label: string; readonly receipt: CosProofReceipt } | null = null;
  let draftPrompt: DraftPromptState | null = null;
  let refreshSeq = 0;
  let activeRefresh: AbortController | null = null;
  const inFlight = new Set<string>();

  const runOverlay = new Map<string, LoopRunStatus>();
  const scopeOverlay = new Map<string, boolean>();
  const hiddenDrafts = new Set<string>();
  const snoozedIds = new Set<string>();
  const overlay = {
    runStatus: runOverlay,
    scopePaused: scopeOverlay,
    hiddenDrafts,
    snoozedIds,
  };

  // Persistent shell skeleton (single bounded scroller, 5 distinct bands).
  const shell = mkEl(doc, 'div', 'cos-root');
  shell.dataset['cosCockpit'] = '1';
  const header = mkEl(doc, 'header', 'cos-header');
  const titleWrap = mkEl(doc, 'div', 'cos-header-start');
  const heading = mkEl(doc, 'h2', 'cos-title', 'Chief of Staff');
  const freshness = mkEl(doc, 'span', 'cos-freshness', 'Loading…');
  freshness.dataset['part'] = 'freshness';
  titleWrap.append(heading, freshness);

  const headerEnd = mkEl(doc, 'div', 'cos-header-end');
  const headerPill = createListeningPill(doc, { count: null, offline });
  headerPill.dataset['part'] = 'header-listening-pill';
  const refreshBtn = mkButton(doc, 'Refresh', {
    variant: 'ghost',
    action: 'refresh',
    onPress: () => {
      void refresh();
    },
  });
  headerEnd.append(headerPill, refreshBtn);
  header.append(titleWrap, headerEnd);

  const scopeBar = mkEl(doc, 'div', 'cos-scope-bar');
  scopeBar.dataset['part'] = 'scope-bar';
  scopeBar.setAttribute('role', 'group');
  scopeBar.setAttribute('aria-label', 'Filter by scope');
  scopeBar.hidden = true;

  const scroller = doc.createElement('imp-scroll');
  scroller.className = 'cos-scroll';
  const content = mkEl(doc, 'div', 'cos-content');
  const banners = mkEl(doc, 'div', 'cos-banners');
  banners.dataset['part'] = 'banners';
  const grid = mkEl(doc, 'div', 'cos-grid');
  const colPrimary = mkEl(doc, 'div', 'cos-col');
  const colSecondary = mkEl(doc, 'div', 'cos-col');

  const loopsPill = createListeningPill(doc, { count: null, offline });
  loopsPill.dataset['part'] = 'loops-listening-pill';

  const bandAttention = mkBand(doc, 'attention', 'Attention & Brief', true);
  const bandDrafts = mkBand(doc, 'drafts', 'Staged Drafts & Approvals', true);
  const bandCommitments = mkBand(doc, 'commitments', 'Commitments & Follow-ups', true);
  const bandLoops = mkBand(doc, 'loops', 'Active Loops & Listening Triggers', true, loopsPill);
  const bandRoutines = mkBand(doc, 'routines', 'Routines & Cadence', false);

  colPrimary.append(bandAttention.section, bandDrafts.section, bandCommitments.section);
  colSecondary.append(bandLoops.section, bandRoutines.section);
  grid.append(colPrimary, colSecondary);
  content.append(banners, grid);
  scroller.appendChild(content);
  shell.append(header, scopeBar, scroller);
  root.replaceChildren(shell);
  attachStickySections(scroller, { signal: ac.signal, maxMobileLevels: 1 });

  const mutationsBlocked = (): boolean => offline || !viewer.startsWith('human:');
  const blockedReason = (): string | undefined => {
    if (offline) return 'Unavailable while offline.';
    if (!viewer.startsWith('human:')) return 'Sign in as a human principal to run actions.';
    return undefined;
  };

  function focusDraftTrigger(draftId: string, mode: DraftPromptMode): void {
    const action = mode === 'edit' ? 'edit-toggle' : 'reject-toggle';
    const items = bandDrafts.body.querySelectorAll<HTMLElement>('[data-draft-id]');
    for (const item of items) {
      if (item.dataset['draftId'] === draftId) {
        item.querySelector<HTMLElement>(`imp-button[data-action="${action}"]`)?.focus();
        break;
      }
    }
  }

  function applyOptimistic(req: CosControlReq): () => void {
    if (req.action === 'pause_scope' && req.scope_id) {
      const id = req.scope_id;
      const had = scopeOverlay.has(id);
      const prev = scopeOverlay.get(id);
      scopeOverlay.set(id, true);
      return () => (had ? scopeOverlay.set(id, Boolean(prev)) : scopeOverlay.delete(id));
    }
    if (req.action === 'resume_scope' && req.scope_id) {
      const id = req.scope_id;
      const had = scopeOverlay.has(id);
      const prev = scopeOverlay.get(id);
      scopeOverlay.set(id, false);
      return () => (had ? scopeOverlay.set(id, Boolean(prev)) : scopeOverlay.delete(id));
    }
    if (req.run_id) {
      const nextMap: Partial<Record<CosControlAction, LoopRunStatus>> = {
        pause_run: 'paused',
        resume_run: 'ready',
        kick_run: 'ready',
        reset_breaker: 'ready',
        cancel_run: 'done',
      };
      const next = nextMap[req.action];
      if (next) {
        const id = req.run_id;
        const prev = runOverlay.get(id);
        runOverlay.set(id, next);
        return () => (prev ? runOverlay.set(id, prev) : runOverlay.delete(id));
      }
    }
    if (
      req.draft_id &&
      (req.action === 'approve_draft' ||
        req.action === 'reject_draft' ||
        req.action === 'edit_draft')
    ) {
      const id = req.draft_id;
      hiddenDrafts.add(id);
      return () => hiddenDrafts.delete(id);
    }
    return () => {};
  }

  async function runControl(
    input: Omit<CosControlReq, 'provenance' | 'caller_principal' | 'client_op_id'>,
    dedupeKey: string,
  ): Promise<CosControlResp | null> {
    if (ac.signal.aborted || inFlight.has(dedupeKey)) return null;
    if (offline) {
      actionError = 'Cannot send control actions while offline.';
      render();
      return null;
    }
    let req: CosControlReq;
    try {
      req = buildCosControlReq({
        ...input,
        caller_principal: viewer,
        client_op_id: mintClientOpId(),
      });
    } catch (err) {
      actionError = err instanceof Error ? err.message : 'Invalid control request.';
      render();
      return null;
    }

    const labels = ACTION_LABELS[req.action];
    inFlight.add(dedupeKey);
    actionError = null;
    const savedPrompt = draftPrompt;
    if (req.draft_id && draftPrompt?.draftId === req.draft_id) draftPrompt = null;
    const rollback = applyOptimistic(req);
    const working = toasts.open(labels.working);
    render();

    try {
      const resp = await sendCosControl(host, req, ac.signal);
      if (ac.signal.aborted) return null;
      lastReceipt = { label: labels.done, receipt: resp.receipt };
      const undoHint = resp.receipt.undo;
      const undoReq = undoHint ? buildUndoControlReq(undoHint, viewer) : null;
      const receiptDesc = `seq ${resp.receipt.store_seq} · ${resp.receipt.op_id}`;
      toasts.settle(working, {
        title: labels.done,
        description: receiptDesc,
        tone: 'ok',
        ...(undoHint && undoReq
          ? {
              undoLabel: undoHint.label,
              undo: async () => {
                await triggerUndo(undoHint);
              },
            }
          : {}),
      });
      announce(`${labels.done}, sequence ${resp.receipt.store_seq}`);
      await refresh(rollback);
      return resp;
    } catch (err) {
      if (ac.signal.aborted) return null;
      rollback();
      if (savedPrompt && req.draft_id === savedPrompt.draftId) draftPrompt = savedPrompt;
      const isConflict = err instanceof CosApiError && err.status === 409;
      const msg = err instanceof Error && err.message ? err.message : 'Control action failed.';
      if (err instanceof CosApiError && err.offline) offline = true;
      actionError = isConflict ? `Conflict — changes rolled back: ${msg}` : msg;
      toasts.settle(working, {
        title: isConflict ? 'Conflict — rolled back' : 'Action failed',
        description: msg,
        tone: 'danger',
      });
      render();
      return null;
    } finally {
      inFlight.delete(dedupeKey);
    }
  }

  async function triggerUndo(undo: NonNullable<CosProofReceipt['undo']>): Promise<void> {
    const req = buildUndoControlReq(undo, viewer);
    if (!req) return;
    await runControl(
      {
        action: req.action,
        ...(req.run_id ? { run_id: req.run_id } : {}),
        ...(req.scope_id ? { scope_id: req.scope_id } : {}),
        ...(req.draft_id ? { draft_id: req.draft_id } : {}),
        ...(req.reason ? { reason: req.reason } : {}),
      },
      `undo:${req.action}:${req.run_id ?? req.scope_id ?? req.draft_id ?? ''}`,
    );
  }

  async function confirmOneWay(opts: ConfirmGateOptions): Promise<boolean> {
    const fn = host.confirm ?? confirmGate;
    return fn({
      ...opts,
      signal: ac.signal,
      ...(host.confirmGuardMs !== undefined ? { guardMs: host.confirmGuardMs } : {}),
    });
  }

  async function approveDraft(draft: CosDraftItem): Promise<void> {
    const ok = await confirmOneWay({
      title: `Approve & send via ${draft.targetTool}?`,
      description: `Scope: ${draft.scopeId}. Digest: ${draft.payloadSha256}. This is a one-way action bound to the exact reviewed payload.`,
      confirmLabel: 'Approve & Send',
      cancelLabel: 'Cancel',
      tone: 'danger',
      reversibility: 'one-way',
    });
    if (!ok || ac.signal.aborted) return;
    await runControl(
      {
        action: 'approve_draft',
        draft_id: draft.id,
        run_id: draft.loopRunId,
        scope_id: draft.scopeId,
        expected_version: draft.version,
        expected_payload_sha256: draft.payloadSha256,
      },
      `draft:${draft.id}`,
    );
  }

  async function cancelRun(run: CosLoopRunItem): Promise<void> {
    const ok = await confirmOneWay({
      title: `Cancel loop "${run.loopTitle}"?`,
      description: `Scope: ${run.scopeId}. Cancelling a loop run is terminal and cannot be undone.`,
      confirmLabel: 'Cancel loop',
      cancelLabel: 'Keep running',
      tone: 'danger',
      reversibility: 'one-way',
    });
    if (!ok || ac.signal.aborted) return;
    await runControl(
      {
        action: 'cancel_run',
        run_id: run.id,
        scope_id: run.scopeId,
        expected_version: run.version,
      },
      `run:${run.id}`,
    );
  }

  function renderScopeBar(view: CosCockpitView): void {
    scopeBar.hidden = !view.showScopeBar;
    if (!view.showScopeBar) {
      scopeBar.replaceChildren();
      return;
    }
    const mkChip = (label: string, value: string | null, selected: boolean, paused: boolean): ImpChip => {
      const chip = doc.createElement('imp-chip') as ImpChip;
      chip.setAttribute('size', 'sm');
      chip.setAttribute('value', value ?? '');
      if (paused) chip.setAttribute('tone', 'warn');
      else if (selected) chip.setAttribute('tone', 'accent');
      if (selected) chip.setAttribute('selected', '');
      chip.dataset['scope'] = value ?? 'all';
      chip.textContent = label;
      chip.addEventListener('imp-change', () => setScope(value));
      return chip;
    };
    const chips: ImpChip[] = [
      mkChip(`All scopes (${view.scopes.length})`, null, view.activeScope === null, false),
    ];
    for (const s of view.scopes) {
      const label = s.paused ? `${s.scopeId} · paused` : s.scopeId;
      chips.push(mkChip(label, s.scopeId, view.activeScope === s.scopeId, s.paused));
    }
    scopeBar.replaceChildren(...chips);
  }

  function renderBanners(view: CosCockpitView): void {
    const nodes: HTMLElement[] = [];
    if (offline) {
      const retry = mkButton(doc, 'Retry', {
        variant: 'secondary',
        action: 'retry-offline',
        onPress: () => {
          offline = false;
          void refresh();
        },
      });
      if (!snapshot) {
        nodes.push(
          mkState(
            doc,
            'offline',
            'Offline',
            'No cached Chief of Staff snapshot is available. Reconnect to load Store state.',
            retry,
          ),
        );
      } else {
        nodes.push(
          mkCallout(
            doc,
            'warning',
            'Offline snapshot',
            'Showing the last loaded Store snapshot. Control actions are paused until you reconnect.',
            { actions: [retry], part: 'offline-banner' },
          ),
        );
      }
    } else if (loadError) {
      const retry = mkButton(doc, 'Retry', {
        variant: 'secondary',
        action: 'retry-error',
        onPress: () => {
          void refresh();
        },
      });
      if (!snapshot) {
        nodes.push(mkState(doc, 'error', 'Could not load cockpit', loadError, retry));
      } else {
        nodes.push(
          mkCallout(doc, 'danger', 'Refresh failed', loadError, {
            actions: [retry],
            part: 'error-banner',
          }),
        );
      }
    }

    if (actionError) {
      nodes.push(
        mkCallout(doc, 'danger', 'Action not applied', actionError, {
          dismissible: true,
          part: 'action-error',
          onClose: () => {
            actionError = null;
          },
        }),
      );
    }

    if (lastReceipt) {
      const { label, receipt } = lastReceipt;
      const actions: HTMLElement[] = [];
      const undo = receipt.undo;
      if (undo && viewer.startsWith('human:') && buildUndoControlReq(undo, viewer)) {
        actions.push(
          mkButton(doc, `Undo: ${undo.label}`, {
            variant: 'secondary',
            action: 'undo-receipt',
            disabled: offline,
            onPress: () => {
              void triggerUndo(undo);
            },
          }),
        );
      }
      const c = mkCallout(
        doc,
        'success',
        label,
        `Receipt ${receipt.op_id} · seq ${receipt.store_seq} · ${receipt.door}`,
        {
          dismissible: true,
          part: 'proof-receipt',
          actions,
          onClose: () => {
            lastReceipt = null;
          },
        },
      );
      c.dataset['opId'] = receipt.op_id;
      c.dataset['storeSeq'] = String(receipt.store_seq);
      nodes.push(c);
    }

    if (view.pendingUpgradeDiffs.length > 0) {
      const pkgs = view.pendingUpgradeDiffs
        .map((d) => `${escapeApprovalText(d.providerPkg)} (${d.providerRing})`)
        .join(', ');
      const count = view.pendingUpgradeDiffs.length;
      nodes.push(
        mkCallout(
          doc,
          'warning',
          count === 1
            ? '1 contributor upgrade awaiting approval'
            : `${formatCount(count)} contributor upgrades awaiting approval`,
          `Execution paused for ${pkgs}. Expand Routines & Cadence to inspect the manifest diff and candidate SHA-256.`,
          { part: 'upgrade-diff-banner' },
        ),
      );
    }

    if (!snapshot && loading && !loadError && !offline) {
      const wait = mkEmptyLine(doc, 'Loading…');
      wait.dataset['part'] = 'loading';
      wait.setAttribute('aria-busy', 'true');
      nodes.push(wait);
    }

    if (snapshot && !loading && !view.hasAnyContent && !offline && !loadError) {
      const sc = mkState(
        doc,
        'empty',
        'All quiet',
        'No pending decisions, staged drafts, open commitments, or active loops in this view.',
      );
      sc.dataset['part'] = 'empty-state';
      nodes.push(sc);
    }

    banners.replaceChildren(...nodes);
  }

  const decisionCards = new Map<string, { readonly card: HTMLElement; readonly body: HTMLElement }>();
  const canOpenThread = Boolean(host.onOpenThread || ctx.dispatch);
  const openDecisionThread = (threadId: string, channel?: string): void => {
    const ch = (channel ?? '').trim();
    if (host.onOpenThread) {
      host.onOpenThread(threadId, ch || undefined);
    } else if (ctx.dispatch) {
      const args: JsonObject = { view: 'chat', thread: threadId, ...(ch ? { channel: ch } : {}) };
      void Promise.resolve(ctx.dispatch('workbench.navigate', args)).catch(() => {});
    }
  };

  async function runDecisionAction(
    item: CosAttentionItem,
    spec: DecisionActionSpec,
    onDone?: (json: unknown) => void,
  ): Promise<boolean> {
    const key = `decision:${item.id}`;
    if (ac.signal.aborted || mutationsBlocked() || inFlight.has(key)) return false;
    if (spec.door === 'one_way') {
      const ok = await (host.confirm ?? confirmGate)({
        title: spec.confirm?.title || `${spec.label}?`,
        description: spec.confirm?.message || item.title,
        confirmLabel: spec.confirm?.confirm_label || spec.label,
        tone: 'danger',
        reversibility: 'one-way',
        signal: ac.signal,
        ...(host.confirmGuardMs !== undefined ? { guardMs: host.confirmGuardMs } : {}),
        ...(doc.body ? { host: doc.body } : {}),
      });
      if (!ok || ac.signal.aborted || mutationsBlocked() || inFlight.has(key)) return false;
    }
    inFlight.add(key);
    actionError = null;
    const isDisc = spec.id === 'start_discussion';
    const isOther = spec.id === 'other_direction';
    const optHide = spec.resolves !== false && spec.door === 'two_way' && !isDisc && spec.id !== 'ask_question';
    if (optHide) {
      snoozedIds.add(item.id);
      render();
    }
    const working = toasts.open(isDisc ? 'Starting thread…' : isOther ? 'Sending decision…' : `${spec.label}…`);
    const bodyOp = typeof spec.body['client_op_id'] === 'string' ? spec.body['client_op_id'].trim() : '';
    const opId = bodyOp || mintClientOpId(now());
    try {
      const resp = await sendCosDecisionRespond(host, item.id, spec.body, viewer, opId, ac.signal);
      if (ac.signal.aborted) return false;
      toasts.settle(working, {
        title: isDisc ? 'Discussion thread opened' : isOther ? 'Decision sent' : `${spec.label} done`,
        tone: 'ok',
      });
      onDone?.({ discussion_thread_id: resp.discussionThreadId, channel: resp.channel });
      inFlight.delete(key);
      await refresh();
      if (optHide) {
        snoozedIds.delete(item.id);
        if (!ac.signal.aborted) render();
      }
      return true;
    } catch (err) {
      inFlight.delete(key);
      if (optHide) snoozedIds.delete(item.id);
      if (ac.signal.aborted) return false;
      const isConflict = err instanceof CosApiError && err.status === 409;
      const msg = err instanceof Error && err.message ? err.message : 'Decision action failed.';
      if (err instanceof CosApiError && err.offline) offline = true;
      actionError = isConflict ? `Conflict — refreshed: ${msg}` : msg;
      toasts.settle(working, {
        title: isConflict ? 'Decision conflict' : 'Decision failed',
        description: msg,
        tone: isConflict ? 'warn' : 'danger',
      });
      if (isConflict) void refresh();
      render();
      return false;
    } finally {
      inFlight.delete(key);
    }
  }

  function renderAttentionRow(item: CosAttentionItem, showScope: boolean): HTMLElement {
    if (item.decision && !item.draftId) {
      const dec = item.decision;
      let entry = decisionCards.get(item.id);
      if (!entry) {
        const card = doc.createElement('imp-decision-card');
        card.setAttribute('kind', 'decision');
        card.dataset['attentionId'] = item.id;
        card.dataset['canonical'] = 'true';
        const body = mkEl(doc, 'div', 'imp-decision-card-body');
        card.appendChild(body);
        entry = { card, body };
        decisionCards.set(item.id, entry);
      }
      const onSnooze = host.onSnooze;
      const nowMs = now();
      renderCanonicalDecisionCard(doc, dec, {
        host: entry.body,
        busy: mutationsBlocked() || inFlight.has(`decision:${item.id}`),
        expectedVersion: item.version,
        signal: ac.signal,
        ...(item.requestedBy ? { requestedBy: item.requestedBy } : {}),
        formatTime: (ms) => formatRelativeTime(ms, { now: nowMs }),
        ...(item.legacyDecision ? { legacy: true } : {}),
        channel: item.channel,
        onAction: (spec, onDone) => runDecisionAction(item, spec, onDone),
        ...(canOpenThread ? { onOpenThread: openDecisionThread } : {}),
        ...(onSnooze
          ? {
              snoozeLabel: 'Snooze 3h',
              onSnooze: () => {
                snoozedIds.add(item.id);
                render();
                void Promise.resolve(onSnooze(item.id, now() + SNOOZE_3H_MS)).catch((err: unknown) => {
                  snoozedIds.delete(item.id);
                  actionError = err instanceof Error ? err.message : 'Snooze failed.';
                  render();
                });
              },
            }
          : {}),
      });
      return entry.card;
    }
    const row = mkEl(doc, 'div', 'cos-row');
    row.dataset['attentionId'] = item.id;
    const main = mkEl(doc, 'div', 'cos-row-main');
    const title = mkEl(doc, 'span', 'cos-row-title', item.title);
    title.title = item.title;
    const meta = mkEl(
      doc,
      'span',
      'cos-row-meta',
      showScope ? `${item.subtitle} · ${item.scopeId}` : item.subtitle,
    );
    main.append(title, meta);
    const trail = mkEl(doc, 'div', 'cos-row-trail');
    trail.appendChild(mkBadge(doc, item.reason, reasonTone(item.reason), true));
    if (host.onSnooze) {
      const onSnooze = host.onSnooze;
      trail.appendChild(
        mkButton(doc, 'Snooze 3h', {
          variant: 'ghost',
          action: 'snooze',
          disabled: offline,
          onPress: () => {
            snoozedIds.add(item.id);
            render();
            void Promise.resolve(onSnooze(item.id, now() + SNOOZE_3H_MS)).catch((err: unknown) => {
              snoozedIds.delete(item.id);
              actionError = err instanceof Error ? err.message : 'Snooze failed.';
              render();
            });
          },
        }),
      );
    }
    row.append(main, trail);
    return row;
  }

  function renderProposalRow(prop: CosProposalItem): HTMLElement {
    const row = mkEl(doc, 'div', 'cos-row');
    row.dataset['proposalId'] = prop.id;
    const main = mkEl(doc, 'div', 'cos-row-main');
    main.append(
      mkEl(doc, 'span', 'cos-row-title', prop.title),
      mkEl(
        doc,
        'span',
        'cos-row-meta',
        `${prop.origin} · ${formatCount(prop.evidenceCount)} ${prop.evidenceCount === 1 ? 'signal' : 'signals'} · needs owner endorsement`,
      ),
    );
    const trail = mkEl(doc, 'div', 'cos-row-trail');
    trail.appendChild(mkBadge(doc, 'kb:proposed', 'info', true));
    row.append(main, trail);
    return row;
  }

  function renderAttentionBand(view: CosCockpitView): void {
    bandAttention.meta.textContent = `${formatCount(view.openFlagsCount)} / ${formatCount(view.maxOpenFlags)} open`;
    const out: HTMLElement[] = [];
    const showScope = view.showScopeBar && view.activeScope === null;
    if (view.waitingOnMe.length > 0) {
      out.push(mkEl(doc, 'div', 'cos-group-label', `Waiting on me (${view.waitingOnMe.length})`));
      for (const it of view.waitingOnMe) out.push(renderAttentionRow(it, showScope));
    }
    if (view.needsAttention.length > 0) {
      out.push(
        mkEl(doc, 'div', 'cos-group-label', `Needs attention (${view.needsAttention.length})`),
      );
      for (const it of view.needsAttention) out.push(renderAttentionRow(it, showScope));
    }
    if (view.proposals.length > 0) {
      out.push(
        mkEl(
          doc,
          'div',
          'cos-group-label',
          `Proposed preferences (${view.proposals.length})`,
        ),
      );
      for (const p of view.proposals) out.push(renderProposalRow(p));
    }
    if (out.length === 0) {
      out.push(mkEmptyLine(doc, 'Nothing needs your attention right now.'));
    }
    const liveDecIds = new Set<string>();
    for (const it of view.waitingOnMe) if (it.decision && !it.draftId) liveDecIds.add(it.id);
    for (const it of view.needsAttention) if (it.decision && !it.draftId) liveDecIds.add(it.id);
    for (const id of decisionCards.keys()) {
      if (!liveDecIds.has(id) && !inFlight.has(`decision:${id}`)) decisionCards.delete(id);
    }
    bandAttention.body.replaceChildren(...out);
  }

  function renderDraftItem(draft: CosDraftItem): HTMLElement {
    const item = mkEl(doc, 'article', 'cos-draft');
    item.dataset['draftId'] = draft.id;
    item.dataset['payloadSha256'] = draft.payloadSha256;

    const head = mkEl(doc, 'div', 'cos-draft-head');
    head.appendChild(mkEl(doc, 'h4', 'cos-draft-title', draft.previewSummary));
    const chips = mkEl(doc, 'div', 'cos-badges');
    const approver = formatPrincipal(draft.approverPrincipal);
    chips.appendChild(mkBadge(doc, `AgentSelf → ${approver}`, 'accent'));
    const trust = trustBadgeMeta(draft.trustClass);
    chips.appendChild(mkBadge(doc, trust.label, trust.tone, true));
    chips.appendChild(mkBadge(doc, `scope:${draft.scopeId}`, 'neutral'));
    chips.appendChild(mkBadge(doc, 'one-way', 'warn'));
    if (draft.crossesScope) {
      chips.appendChild(mkBadge(doc, 'Declassify required', 'danger', true));
    }
    if (draft.expired) {
      chips.appendChild(mkBadge(doc, 'Expired', 'danger', true));
    }
    if (draft.scopePaused) {
      chips.appendChild(mkBadge(doc, 'Scope paused', 'warn', true));
    }
    head.appendChild(chips);

    const meta = mkEl(
      doc,
      'div',
      'cos-draft-meta',
      `${draft.targetTool} · sha256:${draft.payloadSha256 || MISSING_VALUE}`,
    );

    const pre = mkEl(doc, 'pre', 'cos-payload', draft.payloadText);
    pre.dataset['part'] = 'draft-payload';

    const blocked = mutationsBlocked() || draft.scopePaused;
    const wrongApprover =
      Boolean(viewer) &&
      Boolean(draft.approverPrincipal) &&
      viewer.toLowerCase() !== draft.approverPrincipal.toLowerCase();
    const disableAll = blocked || wrongApprover;
    const baseTitle =
      blockedReason() ??
      (draft.scopePaused
        ? `Scope "${draft.scopeId}" is paused.`
        : wrongApprover
          ? `Only ${draft.approverPrincipal} can decide this draft.`
          : undefined);

    const activePrompt = draftPrompt?.draftId === draft.id ? draftPrompt : null;
    const actions = mkEl(doc, 'div', 'cos-actions');
    const approveTitle = draft.expired ? 'Draft has expired.' : baseTitle;
    actions.appendChild(
      mkButton(doc, 'Approve & Send', {
        variant: 'primary',
        action: 'approve-draft',
        disabled: disableAll || draft.expired,
        ...(approveTitle ? { title: approveTitle } : {}),
        onPress: () => {
          void approveDraft(draft);
        },
      }),
    );

    const togglePrompt = (mode: DraftPromptMode) => {
      if (draftPrompt && draftPrompt.draftId === draft.id && draftPrompt.mode === mode) {
        draftPrompt = null;
        render();
        focusDraftTrigger(draft.id, mode);
        return;
      }
      draftPrompt = {
        draftId: draft.id,
        mode,
        text: draftPrompt?.draftId === draft.id ? draftPrompt.text : '',
      };
      render();
      const box = bandDrafts.body.querySelector<ImpTextarea>(
        `[data-draft-id="${CSS.escape(draft.id)}"] imp-textarea`,
      );
      (box?.textareaElement ?? box)?.focus();
    };

    const editTitle = !draft.canEdit ? 'This loop step does not declare an on_edit route.' : baseTitle;
    actions.appendChild(
      mkButton(doc, 'Edit', {
        variant: 'secondary',
        action: 'edit-toggle',
        disabled: disableAll || !draft.canEdit,
        ariaExpanded: activePrompt?.mode === 'edit',
        ...(editTitle ? { title: editTitle } : {}),
        onPress: () => togglePrompt('edit'),
      }),
    );
    actions.appendChild(
      mkButton(doc, 'Reject', {
        variant: 'secondary',
        action: 'reject-toggle',
        disabled: disableAll,
        ariaExpanded: activePrompt?.mode === 'reject',
        ...(baseTitle ? { title: baseTitle } : {}),
        onPress: () => togglePrompt('reject'),
      }),
    );

    item.append(head, meta, pre, actions);

    if (activePrompt) {
      const form = mkEl(doc, 'div', 'cos-draft-prompt');
      form.dataset['part'] = 'draft-prompt';
      form.dataset['mode'] = activePrompt.mode;
      const isEdit = activePrompt.mode === 'edit';
      const ta = doc.createElement('imp-textarea') as ImpTextarea;
      ta.setAttribute('rows', '2');
      ta.setAttribute(
        'aria-label',
        isEdit ? 'Edit guidance for draft' : 'Optional rejection reason',
      );
      ta.setAttribute(
        'placeholder',
        isEdit ? 'Describe the change to make before re-staging…' : 'Optional reason for rejecting…',
      );
      ta.value = activePrompt.text;
      ta.addEventListener('imp-input', () => {
        if (draftPrompt?.draftId === draft.id) draftPrompt.text = ta.value;
      });
      ta.addEventListener('keydown', (ev: KeyboardEvent) => {
        if (ev.isComposing) return;
        if (ev.key === 'Escape') {
          ev.preventDefault();
          ev.stopPropagation();
          const m = activePrompt.mode;
          draftPrompt = null;
          render();
          focusDraftTrigger(draft.id, m);
        }
      });
      const formActions = mkEl(doc, 'div', 'cos-actions');
      formActions.append(
        mkButton(doc, isEdit ? 'Send edit' : 'Confirm reject', {
          variant: isEdit ? 'secondary' : 'danger',
          action: isEdit ? 'submit-edit' : 'submit-reject',
          disabled: disableAll,
          onPress: () => {
            const reason = (ta.value || activePrompt.text).trim();
            void runControl(
              {
                action: isEdit ? 'edit_draft' : 'reject_draft',
                draft_id: draft.id,
                run_id: draft.loopRunId,
                scope_id: draft.scopeId,
                expected_version: draft.version,
                expected_payload_sha256: draft.payloadSha256,
                ...(reason ? { reason } : {}),
              },
              `draft:${draft.id}`,
            );
          },
        }),
        mkButton(doc, 'Cancel', {
          variant: 'ghost',
          action: 'cancel-prompt',
          onPress: () => {
            const m = activePrompt.mode;
            draftPrompt = null;
            render();
            focusDraftTrigger(draft.id, m);
          },
        }),
      );
      form.append(ta, formActions);
      item.appendChild(form);
    }

    return item;
  }

  function renderDraftsBand(view: CosCockpitView): void {
    bandDrafts.meta.textContent = `${formatCount(view.drafts.length)} pending`;
    if (view.drafts.length === 0) {
      bandDrafts.body.replaceChildren(mkEmptyLine(doc, 'No staged drafts awaiting approval.'));
      return;
    }
    bandDrafts.body.replaceChildren(...view.drafts.map(renderDraftItem));
  }

  function renderCommitmentRow(item: CosCommitmentItem, nowMs: number, showScope: boolean): HTMLElement {
    const row = mkEl(doc, 'div', 'cos-row');
    row.dataset['commitmentId'] = item.id;
    const main = mkEl(doc, 'div', 'cos-row-main');
    const title = mkEl(doc, 'span', 'cos-row-title', item.title);
    title.title = item.title;
    const otherParty =
      item.direction === 'you_owe' ? item.counterparty : item.ownerPrincipal || item.counterparty;
    const parts = [
      item.direction === 'you_owe' ? 'You owe' : 'Owed to you',
      otherParty ? formatPrincipal(otherParty) : null,
      formatDueLabel(item.dueAtMs, nowMs),
      showScope ? item.scopeId : null,
    ].filter((p): p is string => Boolean(p));
    main.append(title, mkEl(doc, 'span', 'cos-row-meta', parts.join(' · ')));
    const trail = mkEl(doc, 'div', 'cos-row-trail');
    if (item.overdue) trail.appendChild(mkBadge(doc, 'Overdue', 'danger', true));
    if (host.onPromoteCommitment) {
      const onPromote = host.onPromoteCommitment;
      trail.appendChild(
        mkButton(doc, 'Promote', {
          variant: 'ghost',
          action: 'promote-commitment',
          disabled: offline,
          onPress: () => {
            void onPromote(item);
          },
        }),
      );
    }
    row.append(main, trail);
    return row;
  }

  function renderCommitmentsBand(view: CosCockpitView, nowMs: number): void {
    bandCommitments.meta.textContent = `${formatCount(view.commitments.length)} open`;
    if (view.commitments.length === 0) {
      bandCommitments.body.replaceChildren(mkEmptyLine(doc, 'No open commitments.'));
      return;
    }
    const showScope = view.showScopeBar && view.activeScope === null;
    bandCommitments.body.replaceChildren(
      ...view.commitments.map((c) => renderCommitmentRow(c, nowMs, showScope)),
    );
  }

  function renderScopePolicyRow(scope: CosScopeStatus): HTMLElement {
    const row = mkEl(doc, 'div', 'cos-scope-policy');
    row.dataset['scopePolicy'] = scope.scopeId;
    row.dataset['paused'] = scope.paused ? 'true' : 'false';
    const info = mkEl(doc, 'div', 'cos-row-main');
    const badge = scope.policyError
      ? mkBadge(doc, `${scope.scopeId} · policy invalid`, 'danger', true)
      : scope.paused
        ? mkBadge(doc, `${scope.scopeId} · paused`, 'warn', true)
        : mkBadge(doc, `${scope.scopeId} · active`, 'ok', true);
    info.appendChild(badge);
    if (scope.policyError || scope.pauseReason) {
      info.appendChild(
        mkEl(doc, 'span', 'cos-row-meta', scope.policyError ?? scope.pauseReason ?? ''),
      );
    }
    const action: CosControlAction = scope.paused ? 'resume_scope' : 'pause_scope';
    const reason = blockedReason();
    const btn = mkButton(doc, scope.paused ? 'Resume scope' : 'Pause scope', {
      variant: 'ghost',
      action: scope.paused ? 'resume-scope' : 'pause-scope',
      disabled: mutationsBlocked() || Boolean(scope.policyError),
      ...(reason ? { title: reason } : {}),
      onPress: () => {
        void runControl(
          {
            action,
            scope_id: scope.scopeId,
            ...(scope.policyVersion > 0 ? { expected_version: scope.policyVersion } : {}),
          },
          `scope:${scope.scopeId}`,
        );
      },
    });
    row.append(info, btn);
    return row;
  }

  function renderLoopRow(run: CosLoopRunItem, showScope: boolean): HTMLElement {
    const item = mkEl(doc, 'div', 'cos-loop');
    item.dataset['runId'] = run.id;
    item.dataset['status'] = run.status;

    const top = mkEl(doc, 'div', 'cos-loop-top');
    const label = run.subjectKey ? `${run.loopTitle} · ${run.subjectKey}` : run.loopTitle;
    const title = mkEl(doc, 'span', 'cos-row-title', label);
    title.title = label;
    const st = runStatusMeta(run.status);
    top.append(title, mkBadge(doc, st.label, st.tone, true));

    const steps = mkEl(doc, 'ol', 'cos-steps');
    steps.setAttribute('aria-label', 'Loop steps');
    for (const sid of run.stepIds) {
      const li = mkEl(doc, 'li', sid === run.currentStep ? 'cos-step is-current' : 'cos-step', sid);
      if (sid === run.currentStep) li.setAttribute('aria-current', 'step');
      steps.appendChild(li);
    }

    const iterText =
      run.maxIterations !== null
        ? `iter ${formatCount(run.iteration)}/${formatCount(run.maxIterations)}`
        : `iter ${formatCount(run.iteration)}`;
    const metaParts = [
      iterText,
      formatBudgetLabel(run.tokensRemaining, run.stepsRemaining),
      showScope ? run.scopeId : null,
      run.pauseReason ? `reason: ${run.pauseReason}` : null,
    ].filter((p): p is string => Boolean(p));
    const meta = mkEl(doc, 'div', 'cos-loop-meta', metaParts.join(' · '));

    const actions = mkEl(doc, 'div', 'cos-actions');
    const blocked = mutationsBlocked();
    const bTitle = blockedReason();
    const addRunBtn = (
      text: string,
      action: CosControlAction,
      dataAction: string,
      disabled = false,
      variant: ButtonVariant = 'ghost',
    ) => {
      actions.appendChild(
        mkButton(doc, text, {
          variant,
          action: dataAction,
          disabled: blocked || disabled,
          ...(bTitle ? { title: bTitle } : {}),
          onPress: () => {
            void runControl(
              { action, run_id: run.id, scope_id: run.scopeId, expected_version: run.version },
              `run:${run.id}`,
            );
          },
        }),
      );
    };
    if (run.status === 'paused') {
      addRunBtn('Resume', 'resume_run', 'resume-run', run.scopePaused, 'secondary');
    } else if (run.status === 'circuit_open') {
      addRunBtn('Reset breaker', 'reset_breaker', 'reset-breaker', run.scopePaused, 'secondary');
    } else {
      if (run.status === 'sleeping') {
        addRunBtn('Kick', 'kick_run', 'kick-run', run.scopePaused, 'secondary');
      }
      addRunBtn('Pause', 'pause_run', 'pause-run');
    }
    actions.appendChild(
      mkButton(doc, 'Cancel', {
        variant: 'ghost',
        action: 'cancel-run',
        disabled: blocked,
        ...(bTitle ? { title: bTitle } : {}),
        onPress: () => {
          void cancelRun(run);
        },
      }),
    );

    item.append(top, steps, meta);
    if (run.lastError) {
      item.appendChild(mkEl(doc, 'div', 'cos-error-text', run.lastError));
    }
    item.appendChild(actions);
    return item;
  }

  function renderTriggerRow(trig: CosTriggerItem): HTMLElement {
    const row = mkEl(doc, 'div', 'cos-row');
    row.dataset['triggerId'] = trig.id;
    const main = mkEl(doc, 'div', 'cos-row-main');
    main.append(
      mkEl(doc, 'span', 'cos-row-title', trig.title),
      mkEl(doc, 'span', 'cos-row-meta', `${trig.providerPkg} · ${trig.cadenceLabel}`),
    );
    const trail = mkEl(doc, 'div', 'cos-row-trail');
    const badge = trig.listening
      ? mkBadge(doc, 'Listening', 'ok', true)
      : trig.status === 'available' && trig.scopePaused
        ? mkBadge(doc, 'Paused', 'warn', true)
        : mkBadge(doc, trig.status, catalogStatusTone(trig.status));
    trail.appendChild(badge);
    row.append(main, trail);
    return row;
  }

  function renderLoopsBand(view: CosCockpitView): void {
    bandLoops.meta.textContent = `${formatCount(view.loopRuns.length)} active`;
    const out: HTMLElement[] = [];
    const shownScopes = view.activeScope
      ? view.scopes.filter((s) => s.scopeId === view.activeScope)
      : view.scopes;
    for (const s of shownScopes) {
      if (s.paused || s.policyError || shownScopes.length === 1) {
        out.push(renderScopePolicyRow(s));
      }
    }
    const showScope = view.showScopeBar && view.activeScope === null;
    if (view.loopRuns.length > 0) {
      for (const r of view.loopRuns) out.push(renderLoopRow(r, showScope));
    } else {
      out.push(mkEmptyLine(doc, 'No active loops running.'));
    }
    if (view.triggers.length > 0) {
      out.push(
        mkEl(doc, 'div', 'cos-group-label', `Listening triggers (${view.triggers.length})`),
      );
      for (const t of view.triggers) out.push(renderTriggerRow(t));
    }
    bandLoops.body.replaceChildren(...out);
  }

  function renderRoutineGroup(group: CosRoutineGroup): HTMLElement {
    const wrap = mkEl(doc, 'div', 'cos-routine-group');
    wrap.dataset['providerPkg'] = group.providerPkg;
    const head = mkEl(doc, 'div', 'cos-group-head');
    head.append(
      mkEl(doc, 'span', 'cos-group-label', group.providerPkg),
      mkBadge(doc, group.providerRing, 'neutral'),
    );
    wrap.appendChild(head);
    if (group.pendingUpgradeDiff) {
      const diff = group.pendingUpgradeDiff;
      const callout = mkCallout(
        doc,
        diff.toolWidened ? 'danger' : 'warning',
        diff.toolWidened
          ? 'Upgrade blocked: tool set widened'
          : 'Upgrade blocked: approval required',
        `${formatUpgradeDiffSummary(diff)} · candidate ${diff.candidateSha256}`,
        { part: 'upgrade-diff' },
      );
      callout.dataset['providerPkg'] = diff.providerPkg;
      callout.dataset['reason'] = diff.reason;
      wrap.appendChild(callout);
    }
    for (const loop of group.loops) {
      const row = mkEl(doc, 'div', 'cos-row');
      row.dataset['loopDefId'] = loop.id;
      const main = mkEl(doc, 'div', 'cos-row-main');
      const cooldown = loop.minCooldownMs > 0 ? formatDuration(loop.minCooldownMs) : MISSING_VALUE;
      const meta = `cooldown ${cooldown} · ${loop.enabledInScopes} enabled · ${shortDigest(loop.providerSha256)}`;
      main.append(mkEl(doc, 'span', 'cos-row-title', loop.title), mkEl(doc, 'span', 'cos-row-meta', meta));
      const trail = mkEl(doc, 'div', 'cos-row-trail');
      trail.appendChild(mkBadge(doc, loop.status, catalogStatusTone(loop.status), loop.status === 'pending_approval'));
      row.append(main, trail);
      wrap.appendChild(row);
    }
    for (const trig of group.triggers) {
      const row = mkEl(doc, 'div', 'cos-row');
      const main = mkEl(doc, 'div', 'cos-row-main');
      main.append(
        mkEl(doc, 'span', 'cos-row-title', trig.title),
        mkEl(doc, 'span', 'cos-row-meta', `${trig.listenerKind} · ${trig.cadenceLabel} · ${shortDigest(trig.providerSha256)}`),
      );
      const trail = mkEl(doc, 'div', 'cos-row-trail');
      trail.appendChild(mkBadge(doc, trig.status, catalogStatusTone(trig.status)));
      row.append(main, trail);
      wrap.appendChild(row);
    }
    return wrap;
  }

  function renderRoutinesBand(view: CosCockpitView): void {
    const total = view.routineGroups.reduce((acc, g) => acc + g.loops.length + g.triggers.length, 0);
    const pending = view.pendingUpgradeDiffs.length;
    bandRoutines.meta.textContent =
      pending > 0
        ? `${formatCount(total)} registered · ${formatCount(pending)} pending approval`
        : `${formatCount(total)} registered`;
    if (view.routineGroups.length === 0) {
      bandRoutines.body.replaceChildren(mkEmptyLine(doc, 'No routines registered.'));
      return;
    }
    bandRoutines.body.replaceChildren(...view.routineGroups.map(renderRoutineGroup));
  }

  function render(): void {
    if (ac.signal.aborted) return;
    const nowMs = now();
    const view = projectCockpit(snapshot ?? emptySnapshot(nowMs), {
      nowMs,
      scopeFilter,
      viewerPrincipal: viewer || null,
      offline,
      error: Boolean(loadError),
      overlay,
    });

    refreshBtn.toggleAttribute('loading', loading);
    if (loading && !snapshot) {
      freshness.textContent = 'Loading…';
    } else if (offline) {
      freshness.textContent = view.asOfSeq !== null ? `Offline · seq ${view.asOfSeq}` : 'Offline';
    } else if (view.asOfSeq !== null) {
      freshness.textContent = `seq ${view.asOfSeq}`;
    } else {
      freshness.textContent = 'Direct Store';
    }

    const pillInput = snapshot
      ? {
          count: view.listeningCount,
          pausedCount: view.pausedTriggerCount,
          paused: view.listeningPill.state === 'paused',
          offline,
          error: view.listeningPill.state === 'error',
          noun: 'trigger',
        }
      : { count: null, offline, error: Boolean(loadError), noun: 'trigger' };
    syncListeningPill(headerPill, pillInput);
    syncListeningPill(loopsPill, pillInput);

    renderScopeBar(view);
    renderBanners(view);
    // Before the first snapshot every count is unknown, so never claim there is nothing to do.
    for (const b of [bandAttention, bandDrafts, bandCommitments, bandLoops, bandRoutines]) b.section.hidden = !snapshot;
    renderAttentionBand(view);
    renderDraftsBand(view);
    renderCommitmentsBand(view, nowMs);
    renderLoopsBand(view);
    renderRoutinesBand(view);
  }

  async function refresh(beforeRender?: () => void): Promise<void> {
    if (ac.signal.aborted) return;
    activeRefresh?.abort();
    const reqAc = new AbortController();
    activeRefresh = reqAc;
    const onParentAbort = () => reqAc.abort();
    ac.signal.addEventListener('abort', onParentAbort, { once: true });
    const seq = ++refreshSeq;
    loading = true;
    if (snapshot === null) {
      render();
    } else {
      refreshBtn.toggleAttribute('loading', true);
    }
    try {
      const next = await fetchCosSnapshot(host, reqAc.signal);
      if (ac.signal.aborted || seq !== refreshSeq) return;
      snapshot = next;
      loadError = null;
      offline = false;
    } catch (err) {
      if (ac.signal.aborted || reqAc.signal.aborted || seq !== refreshSeq) return;
      if (err instanceof CosApiError && err.offline) {
        offline = true;
        loadError = null;
      } else {
        loadError = err instanceof Error && err.message ? err.message : 'Failed to read Store.';
      }
    } finally {
      ac.signal.removeEventListener('abort', onParentAbort);
      beforeRender?.();
      if (seq === refreshSeq) {
        loading = false;
        activeRefresh = null;
        render();
      }
    }
  }

  function setScope(next: string | null): void {
    const clean = next?.trim() || null;
    if (scopeFilter === clean) return;
    scopeFilter = clean;
    host.onScopeChange?.(clean);
    render();
  }

  function setOffline(next: boolean): void {
    if (offline === next) return;
    offline = next;
    render();
  }

  win?.addEventListener(
    'offline',
    () => setOffline(true),
    { signal: ac.signal },
  );
  win?.addEventListener(
    'online',
    () => {
      setOffline(false);
      void refresh();
    },
    { signal: ac.signal },
  );

  render();
  if (!host.initialSnapshot && !offline) {
    void refresh();
  } else {
    loading = false;
    render();
  }

  return {
    refresh,
    setScope,
    setOffline,
    dispose(): void {
      activeRefresh?.abort();
      toasts.clear();
      ac.abort();
      root.replaceChildren();
    },
  };
}
