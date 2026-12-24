// workbench.topbar — Passive eyes-top strip: calm breadcrumb caption, <=2 icon-only status slots, always-visible refresh icon, and fixed feedback trigger.
import type { Dispatcher } from '@imp/core/dispatch';
import { MISSING_VALUE, formatRelativeTime } from '@imp/core/format';
import { type ReadonlySignal, effect, signal, untrack } from '@imp/core/reactive';
import type {
  CancelQueuedOptions,
  CancelQueuedResult,
  CommitOp,
  ConflictChoice,
  EditQueuedPatch,
  EditQueuedResult,
  JsonObject,
  JsonValue,
  MutateInput,
  OutboxEntry,
  SyncStatus,
} from '@imp/core/state';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import { type ImpIcon, defineIcon } from '@imp/components/icon';
import '@imp/components/popover';
import type { ImpPopover } from '@imp/components/popover';
import { attachKeyboardScrollAnchor } from '@imp/components/scroll_helpers';
import '@imp/components/tooltip';
import type { ImpTooltip } from '@imp/components/tooltip';
import { FEEDBACK_BUTTON_ID, FEEDBACK_DIALOG_ID, attachFeedbackTriggerGuard, makeFeedbackBugIcon } from './feedback';
import { ACTION_BLOB_UPLOAD, ACTION_FEEDBACK_SUBMIT, ACTION_REPLY_SEND, UNAVAILABLE_OFFLINE } from './offline_cache';

export type ChromeRegion = 'top-status' | 'bottom-nav' | 'bottom-actions';

export type ChromeIndicatorTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';

export interface ChromeSecondaryBadge {
  readonly tone: ChromeIndicatorTone;
  readonly count: number;
  readonly cap?: number;
}

export interface ChromeIndicator {
  readonly tone: ChromeIndicatorTone;
  readonly glyph?: 'dot' | 'triangle' | 'ring';
  readonly count?: number;
  readonly cap?: number;
  /** Optional secondary count badge anchored at the icon's bottom-end corner (hidden when `count < 1`). */
  readonly secondary?: ChromeSecondaryBadge;
  readonly sprite?: () => SVGSVGElement;
  readonly tooltip: string;
  readonly ariaLabel: string;
}

export interface ChromeSlotContribution {
  readonly id: string;
  readonly plugin: string;
  readonly region: ChromeRegion;
  readonly order: number;
  readonly icon: string;
  /** Optional concise single-line label shown in the expanded vertical navigation rail (defaults to `ariaLabel`). */
  readonly label?: string;
  readonly ariaLabel: string;
  readonly disabled?: ReadonlySignal<boolean>;
  readonly action:
    | { readonly kind: 'view'; readonly viewId: string }
    | { readonly kind: 'command'; readonly commandId: string };
  readonly indicator?: ReadonlySignal<ChromeIndicator | null>;
  readonly renderPopover?: (root: HTMLElement, ctx: { readonly close: () => void; readonly signal: AbortSignal }) => void;
  /** Optional v2 widget mount for self-contained icon-only chrome slots. */
  readonly mountWidget?: (host: HTMLElement, signal: AbortSignal) => void | (() => void);
}

export const MAX_TOP_STATUS_SLOTS = 2;

const VIEW_TITLES: Readonly<Record<string, string>> = Object.freeze({
  settings: 'Settings',
});

/** Popup role surfaced on an interactive root breadcrumb trigger. */
export type BreadcrumbPopupKind = 'dialog' | 'menu' | 'listbox';

/** Formats a non-negative navigation/breadcrumb badge count (`''` when `< 1`, capped at `cap+`, default `99`). */
export function formatNavBadgeCount(count: number, cap = 99): string {
  if (!Number.isFinite(count) || count < 1) return '';
  const n = Math.floor(count);
  const c = Number.isFinite(cap) ? Math.max(1, Math.min(999, Math.floor(cap))) : 99;
  return n > c ? `${c}+` : String(n);
}

/** Generic plugin-supplied toggle action bound to a breadcrumb count or mention badge pill. */
export interface BreadcrumbBadgeAction {
  readonly onActivate: (trigger: HTMLButtonElement) => void;
  readonly pressed?: boolean;
  readonly ariaLabel?: string;
  readonly title?: string;
  readonly focusKey?: string;
}

/** Generic plugin-supplied action bound to the active view's root or leaf breadcrumb control. */
export interface BreadcrumbAction {
  readonly onActivate: (trigger: HTMLButtonElement) => void;
  readonly hasPopup?: BreadcrumbPopupKind;
  readonly expanded?: boolean;
  readonly pressed?: boolean;
  readonly controls?: string;
  readonly ariaLabel?: string;
  readonly title?: string;
  /** Subtle non-shifting indicator dot (e.g. unread activity in a sibling section). */
  readonly indicator?: boolean;
  readonly indicatorCount?: number;
  /** Optional direct unread mention count in sibling sections (upgrades indicator to `@`). */
  readonly indicatorMentions?: number;
  /** Optional unread count pill rendered beside the root trigger when it is the sole breadcrumb (depth 1). */
  readonly badgeCount?: number;
  /** Optional direct unread mention count pill paired with `badgeCount` at depth 1. */
  readonly mentionBadgeCount?: number;
  /** Optional toggle action bound to the paired unread count pill (stays visible as `0` while `pressed`). */
  readonly badgeAction?: BreadcrumbBadgeAction;
  /** Optional toggle action bound to the paired mention count pill (stays visible as `@0` while `pressed`). */
  readonly mentionBadgeAction?: BreadcrumbBadgeAction;
  readonly focusKey?: string;
  /** Optional callback receiving the live mounted trigger `<button>` (or `null` when detached). */
  readonly onTriggerChange?: (trigger: HTMLButtonElement | null) => void;
}

/** Single segment rendered in the Workbench top-bar `<nav aria-label="Breadcrumb">`. */
export interface BreadcrumbSegment {
  readonly label: string;
  readonly title?: string;
  readonly meta?: string;
  readonly badge?: number;
  readonly mentionBadge?: number;
  readonly badgeAction?: BreadcrumbBadgeAction;
  readonly mentionBadgeAction?: BreadcrumbBadgeAction;
  readonly onActivate?: () => void;
  readonly action?: BreadcrumbAction;
}

/** Generic plugin-supplied icon-only page action rendered inline in `#pane-topbar` left of status/reload/feedback. */
export interface TopbarViewAction {
  readonly id: string;
  readonly icon: string;
  readonly ariaLabel: string;
  readonly title?: string;
  readonly action?: string;
  readonly part?: string;
  readonly disabled?: boolean;
  readonly loading?: boolean;
  readonly active?: boolean;
  readonly pressed?: boolean;
  readonly hasPopup?: BreadcrumbPopupKind;
  readonly expanded?: boolean;
  readonly controls?: string;
  readonly indicator?: boolean;
  readonly onActivate: (trigger: HTMLButtonElement) => void;
  /** Optional callback receiving the live mounted trigger `<button>` (or `null` when detached). */
  readonly onTriggerChange?: (trigger: HTMLButtonElement | null) => void;
}

/** Single compact tab item rendered inline beside a depth-1 view title in `#pane-topbar`. */
export interface TopbarViewTabItem {
  readonly id: string;
  readonly label: string;
  readonly count?: string;
}

/** Generic plugin-supplied compact inline sub-navigation strip for depth-1 top-level views. */
export interface TopbarViewTabs {
  readonly ariaLabel: string;
  readonly value: string;
  readonly items: readonly TopbarViewTabItem[];
  readonly onChange: (id: string) => void;
}

let topbarActionSeq = 0;

/** Optional reactive wiring for the fixed top-right feedback icon button. */
export interface WorkbenchTopbarFeedbackOptions {
  readonly enabled: ReadonlySignal<boolean>;
  readonly open: ReadonlySignal<boolean>;
  readonly opening?: ReadonlySignal<boolean>;
  readonly queuedCount?: ReadonlySignal<number>;
  readonly chord?: ReadonlySignal<string>;
  readonly onOpen?: (trigger: HTMLButtonElement, source: 'pointer' | 'keyboard') => void | Promise<unknown>;
}

export const SYNC_QUEUE_POPOVER_ID = 'imp-wb-sync-queue';
const SYNC_CHIP_TICK_MS = 60_000;

export interface SyncChipView {
  readonly kind: 'offline' | 'reconnecting' | 'syncing' | 'review';
  readonly tone: 'neutral' | 'accent' | 'warn';
  readonly icon: 'wifi-off' | 'refresh-cw' | 'alert-triangle';
  readonly fullLabel: string;
  readonly compactLabel: string;
  readonly badgeCount: number;
  readonly ariaLabel: string;
  readonly tooltip: string;
  readonly spinning: boolean;
  readonly needsTick: boolean;
}

export interface SyncQueueConflictDiffRow {
  readonly field: string;
  readonly local: string;
  readonly server: string;
}

export interface SyncQueueStateLike {
  readonly sync: ReadonlySignal<SyncStatus>;
  readonly outbox: ReadonlySignal<readonly OutboxEntry[]>;
  enqueue(tx: MutateInput): Promise<OutboxEntry>;
  editQueued(clientOpId: string, patch: EditQueuedPatch): Promise<EditQueuedResult>;
  cancelQueued(clientOpId: string, opts?: CancelQueuedOptions): Promise<CancelQueuedResult>;
  resolveConflict(clientOpId: string, choice: ConflictChoice): Promise<void>;
  checkUnknown(clientOpId: string): Promise<OutboxEntry | undefined>;
  retryUnknown(clientOpId: string): Promise<OutboxEntry | undefined>;
  dismissOp(clientOpId: string): void;
  retryNow(): void;
}

export interface WorkbenchTopbarSyncOptions {
  readonly state: SyncQueueStateLike;
  readonly now?: () => number;
  /** Hides the live `review`-only chip (e.g. mobile full-screen thread view) while keeping active sync/offline visible. */
  readonly hideReview?: ReadonlySignal<boolean>;
  readonly canRestoreDraft?: (entry: OutboxEntry) => boolean;
  readonly onRestoreDraft?: (entry: OutboxEntry) => Promise<boolean> | boolean;
  readonly onNotify?: (message: string, tone: 'neutral' | 'ok' | 'warn' | 'danger') => void;
}

export interface WorkbenchTopbarOptions {
  readonly view: ReadonlySignal<string>;
  readonly getViewTitle?: (viewId: string) => string | undefined;
  readonly breadcrumbs?: ReadonlySignal<readonly BreadcrumbSegment[]>;
  readonly viewActions?: ReadonlySignal<readonly TopbarViewAction[]>;
  readonly viewTabs?: ReadonlySignal<TopbarViewTabs | null>;
  readonly slots: ReadonlySignal<readonly ChromeSlotContribution[]>;
  readonly navigateView: (viewId: string) => void;
  readonly dispatcher: Dispatcher;
  readonly signal: AbortSignal;
  readonly updateAvailable?: ReadonlySignal<string | null>;
  readonly onReload?: () => void | Promise<boolean | void>;
  readonly onOpenSwitcher?: () => void;
  readonly sync?: WorkbenchTopbarSyncOptions;
  readonly feedback?: WorkbenchTopbarFeedbackOptions;
}

const isJsonRecord = (v: unknown): v is JsonObject =>
  typeof v === 'object' && v !== null && !Array.isArray(v);

/** Formats the quiet shell-owned `#pane-topbar` sync chip (`null` when healthy/hidden; `specs/offline.md` §4.3). */
export function formatSyncChipState(sync: SyncStatus, nowMs = Date.now()): SyncChipView | null {
  const reviewCount = Math.max(0, (sync.conflictCount ?? 0) + (sync.unknownCount ?? 0) + (sync.failedCount ?? 0));
  const pendingCount = Math.max(0, sync.visiblePendingCount ?? sync.pendingCount ?? 0);
  const phase = sync.phase;

  if (phase === 'offline') {
    const ts = typeof sync.lastSyncedAt === 'number' && Number.isFinite(sync.lastSyncedAt) ? sync.lastSyncedAt : null;
    const rawAgo = ts !== null ? formatRelativeTime(ts, { now: nowMs, style: 'short' }) : '';
    const ago = rawAgo && rawAgo !== MISSING_VALUE ? rawAgo : '';
    const rawNarrow = ts !== null ? formatRelativeTime(ts, { now: nowMs, style: 'narrow' }) : '';
    const narrow = rawNarrow && rawNarrow !== MISSING_VALUE ? rawNarrow.replace(/\s+ago$/i, '') : '';
    const parts = [ago ? `Offline \u00b7 updated ${ago}` : 'Offline'];
    if (pendingCount > 0) parts.push(`${pendingCount} queued`);
    if (reviewCount > 0) parts.push(`${reviewCount} need review`);
    const fullLabel = parts.join(' \u00b7 ');
    const compactLabel = narrow ? `Offline \u00b7 ${narrow}` : 'Offline';
    const hasWarn = reviewCount > 0 || Boolean(sync.authRequired);
    const detail = sync.authRequired ? 'Session expired \u00b7 sign in to resume syncing' : fullLabel;
    return {
      kind: 'offline',
      tone: hasWarn ? 'warn' : 'neutral',
      icon: hasWarn ? 'alert-triangle' : 'wifi-off',
      fullLabel,
      compactLabel,
      badgeCount: pendingCount + reviewCount,
      ariaLabel: `${detail}. Open Sync & Queue`,
      tooltip: detail,
      spinning: false,
      needsTick: ts !== null,
    };
  }

  if (phase === 'reconnecting') {
    const base = 'Reconnecting\u2026';
    const parts = [base];
    if (pendingCount > 0) parts.push(`${pendingCount} queued`);
    if (reviewCount > 0) parts.push(`${reviewCount} need review`);
    const detail = sync.authRequired ? 'Session expired \u00b7 sign in to resume syncing' : parts.join(' \u00b7 ');
    return {
      kind: 'reconnecting',
      tone: reviewCount > 0 || sync.authRequired ? 'warn' : 'neutral',
      icon: reviewCount > 0 || sync.authRequired ? 'alert-triangle' : 'refresh-cw',
      fullLabel: base,
      compactLabel: base,
      badgeCount: pendingCount + reviewCount,
      ariaLabel: `${detail}. Open Sync & Queue`,
      tooltip: detail,
      spinning: !sync.authRequired && reviewCount === 0,
      needsTick: false,
    };
  }

  if (reviewCount > 0) {
    const fullLabel = `${reviewCount} need review`;
    const detail = pendingCount > 0 ? `${fullLabel} \u00b7 Syncing ${pendingCount}\u2026` : fullLabel;
    return {
      kind: 'review',
      tone: 'warn',
      icon: 'alert-triangle',
      fullLabel,
      compactLabel: '',
      badgeCount: reviewCount,
      ariaLabel: `${detail}. Open Sync & Queue`,
      tooltip: detail,
      spinning: false,
      needsTick: false,
    };
  }

  if (pendingCount > 0) {
    const fullLabel = `Syncing ${pendingCount}\u2026`;
    return {
      kind: 'syncing',
      tone: 'accent',
      icon: 'refresh-cw',
      fullLabel,
      compactLabel: fullLabel,
      badgeCount: 0,
      ariaLabel: `${fullLabel}. Open Sync & Queue`,
      tooltip: fullLabel,
      spinning: phase === 'live',
      needsTick: false,
    };
  }

  return null;
}

/** Collects transitive non-acked `dependsOn` dependent IDs for `rootId` (excluding `rootId`). */
export function collectOutboxDependents(outbox: readonly OutboxEntry[], rootId: string): string[] {
  const seen = new Set<string>([rootId]);
  const out: string[] = [];
  let grew = true;
  while (grew) {
    grew = false;
    for (const e of outbox) {
      if (e.status === 'acked' || seen.has(e.clientOpId)) continue;
      if (e.dependsOn.some((d) => seen.has(d))) {
        seen.add(e.clientOpId);
        out.push(e.clientOpId);
        grew = true;
      }
    }
  }
  return out;
}

function isAttentionStatus(status: OutboxEntry['status']): boolean {
  return status === 'conflict' || status === 'unknown' || status === 'failed';
}

function formatDiffVal(v: unknown): string {
  if (v === undefined) return '(unset)';
  if (typeof v === 'string') return v.length > 160 ? `${v.slice(0, 157)}\u2026` : v;
  try {
    const s = JSON.stringify(v);
    return s.length > 160 ? `${s.slice(0, 157)}\u2026` : s;
  } catch {
    return String(v);
  }
}

function extractLocalFields(entry: OutboxEntry): Record<string, JsonValue> {
  const out: Record<string, JsonValue> = {};
  if (entry.action) {
    const p = entry.action.payload;
    const src = isJsonRecord(p['body']) ? p['body'] : p;
    for (const [k, v] of Object.entries(src)) {
      if (k === 'expected_version' || k === 'attempted' || k === 'context' || k === 'images') continue;
      out[k] = v;
    }
    return out;
  }
  for (const op of entry.ops) {
    if ('PatchNode' in op) Object.assign(out, op.PatchNode.patch);
    else if ('PutNode' in op) Object.assign(out, op.PutNode.body);
    else if ('TablePatch' in op) Object.assign(out, op.TablePatch.fields);
    else if ('TablePut' in op) Object.assign(out, op.TablePut.values);
  }
  return out;
}

/** Builds a compact local-vs-server field diff for a `conflict` outbox entry. */
export function buildConflictDiffRows(entry: OutboxEntry): SyncQueueConflictDiffRow[] {
  const cf = entry.conflict;
  if (!cf) return [];
  const local = extractLocalFields(entry);
  const server = cf.serverFields;
  if (server['__deleted'] === true) {
    return [{ field: 'status', local: 'Modified', server: 'Deleted on server' }];
  }
  const keys = new Set<string>([...Object.keys(local), ...Object.keys(server)]);
  const rows: SyncQueueConflictDiffRow[] = [];
  for (const k of keys) {
    if (k === 'client_op_id' || k === 'created_at' || k === 'updated_at') continue;
    const lv = local[k];
    const sv = server[k];
    if (lv === undefined && Object.keys(local).length > 0) continue;
    const ls = formatDiffVal(lv);
    const ss = formatDiffVal(sv);
    if (ls === ss) continue;
    rows.push({ field: k, local: ls, server: ss });
    if (rows.length >= 8) break;
  }
  if (rows.length === 0) {
    for (const k of Object.keys(server).slice(0, 4)) {
      rows.push({ field: k, local: formatDiffVal(local[k]), server: formatDiffVal(server[k]) });
    }
  }
  return rows;
}

function describeOutboxEntry(entry: OutboxEntry): string {
  if (entry.label?.trim()) return entry.label.trim();
  if (entry.action) {
    const p = entry.action.payload;
    if (entry.action.kind === ACTION_REPLY_SEND && typeof p['body'] === 'string') {
      return `Message: ${p['body'].trim() || '(attachment)'}`.slice(0, 72);
    }
    if (entry.action.kind === ACTION_FEEDBACK_SUBMIT && typeof p['title'] === 'string') {
      return `Feedback: ${p['title'].trim()}`.slice(0, 72);
    }
    return entry.action.kind;
  }
  for (const op of entry.ops) {
    if ('PutNode' in op && typeof op.PutNode.body['body'] === 'string') {
      return `Message: ${op.PutNode.body['body'].trim() || '(attachment)'}`.slice(0, 72);
    }
    if ('PatchNode' in op) return `Update ${op.PatchNode.id}`;
    if ('PutNode' in op) return `Create ${op.PutNode.id ?? 'item'}`;
    if ('TablePut' in op || 'TableDelete' in op || 'TablePatch' in op) return 'Table update';
  }
  return 'Queued change';
}

interface EditableOutboxSpec {
  readonly mode: 'text' | 'json';
  readonly fieldLabel: string;
  readonly initial: string;
  readonly apply: (raw: string, serverVersion?: number) => {
    readonly ops: readonly CommitOp[];
    readonly payload?: JsonObject;
    readonly label?: string;
  };
}

function rebaseActionPayload(payload: JsonObject, serverVersion?: number): JsonObject {
  if (typeof serverVersion !== 'number' || !Number.isFinite(serverVersion)) return payload;
  let next = payload;
  if ('expected_version' in next) {
    next = { ...next, expected_version: serverVersion };
  }
  const body = next['body'];
  if (isJsonRecord(body) && 'expected_version' in body) {
    next = { ...next, body: { ...body, expected_version: serverVersion } };
  }
  return next;
}

function rewriteMessageOpsBody(ops: readonly CommitOp[], body: string): CommitOp[] {
  return ops.map((op) => {
    if ('PutNode' in op && typeof op.PutNode.body['body'] === 'string') {
      return { PutNode: { ...op.PutNode, body: { ...op.PutNode.body, body } } };
    }
    if ('PatchNode' in op && typeof op.PatchNode.patch['body'] === 'string') {
      return { PatchNode: { ...op.PatchNode, patch: { ...op.PatchNode.patch, body } } };
    }
    if ('EmitEvent' in op && op.EmitEvent.payload && typeof op.EmitEvent.payload['body'] === 'string') {
      return { EmitEvent: { ...op.EmitEvent, payload: { ...op.EmitEvent.payload, body } } };
    }
    return op;
  });
}

function getEditableSpec(entry: OutboxEntry): EditableOutboxSpec | null {
  if (entry.action) {
    const { kind, payload } = entry.action;
    if (kind === ACTION_BLOB_UPLOAD) return null;
    if (kind === ACTION_REPLY_SEND && typeof payload['body'] === 'string') {
      return {
        mode: 'text',
        fieldLabel: 'Message',
        initial: payload['body'],
        apply: (raw) => {
          const hasAtt = Array.isArray(payload['attachments']) && payload['attachments'].length > 0;
          if (!raw.trim() && !hasAtt) throw new Error('Message cannot be empty.');
          return {
            ops: entry.ops,
            payload: { ...payload, body: raw },
            label: `Message: ${raw.trim() || '(attachment)'}`.slice(0, 60),
          };
        },
      };
    }
    if (kind === 'channel.update' && typeof payload['description'] === 'string') {
      return {
        mode: 'text',
        fieldLabel: 'Channel topic',
        initial: payload['description'],
        apply: (raw, sv) => ({
          ops: entry.ops.map((op) => ('PatchNode' in op
            ? { PatchNode: { ...op.PatchNode, patch: { ...op.PatchNode.patch, description: raw.trim() } } }
            : op)),
          payload: rebaseActionPayload({ ...payload, description: raw.trim() }, sv),
        }),
      };
    }
    if (kind === 'channel.create' && typeof payload['name'] === 'string') {
      if (entry.status === 'queued' && payload['attempted'] === true) return null;
      return {
        mode: 'text',
        fieldLabel: 'Channel name',
        initial: payload['name'],
        apply: (raw) => {
          const name = raw.trim().toLowerCase().replace(/^[>#]/, '').trim();
          if (!name) throw new Error('Channel name is required.');
          return {
            ops: entry.ops.map((op) => ('PutNode' in op
              ? { PutNode: { ...op.PutNode, id: `channel:${name}`, body: { ...op.PutNode.body, name, label: name } } }
              : op)),
            payload: { ...payload, name },
            label: `Create > ${name}`.slice(0, 60),
          };
        },
      };
    }
    if (kind === ACTION_FEEDBACK_SUBMIT && typeof payload['title'] === 'string') {
      const editable: JsonObject = {
        title: payload['title'],
        body: typeof payload['body'] === 'string' ? payload['body'] : '',
      };
      return {
        mode: 'json',
        fieldLabel: 'Feedback (JSON)',
        initial: JSON.stringify(editable, null, 2),
        apply: (raw) => {
          const parsed: unknown = JSON.parse(raw);
          if (!isJsonRecord(parsed) || typeof parsed['title'] !== 'string' || !parsed['title'].trim()) {
            throw new Error('Provide a JSON object with a non-empty "title".');
          }
          const body = typeof parsed['body'] === 'string' ? parsed['body'] : '';
          return {
            ops: entry.ops,
            payload: { ...payload, title: parsed['title'], body },
            label: `Feedback: ${parsed['title'].trim()}`.slice(0, 60),
          };
        },
      };
    }
    return {
      mode: 'json',
      fieldLabel: 'Payload (JSON)',
      initial: JSON.stringify(payload, null, 2),
      apply: (raw, sv) => {
        const parsed: unknown = JSON.parse(raw);
        if (!isJsonRecord(parsed)) throw new Error('Expected a JSON object.');
        return { ops: entry.ops, payload: rebaseActionPayload(parsed, sv) };
      },
    };
  }

  const msgOp = entry.ops.find((op) => 'PutNode' in op && typeof op.PutNode.body['body'] === 'string');
  if (msgOp && 'PutNode' in msgOp) {
    return {
      mode: 'text',
      fieldLabel: 'Message',
      initial: String(msgOp.PutNode.body['body']),
      apply: (raw) => {
        const hasAtt = Array.isArray(msgOp.PutNode.body['attachments']) && msgOp.PutNode.body['attachments'].length > 0;
        if (!raw.trim() && !hasAtt) throw new Error('Message cannot be empty.');
        return {
          ops: rewriteMessageOpsBody(entry.ops, raw),
          label: `Message: ${raw.trim() || '(attachment)'}`.slice(0, 60),
        };
      },
    };
  }

  const patchIdx = entry.ops.findIndex((op) => 'PatchNode' in op);
  if (patchIdx >= 0) {
    const pOp = entry.ops[patchIdx] as { readonly PatchNode: { readonly id: string; readonly patch: JsonObject } };
    const keys = Object.keys(pOp.PatchNode.patch);
    if (keys.length === 1 && typeof pOp.PatchNode.patch[keys[0]!] === 'string') {
      const k = keys[0]!;
      return {
        mode: 'text',
        fieldLabel: k,
        initial: String(pOp.PatchNode.patch[k]),
        apply: (raw) => ({
          ops: entry.ops.map((op, i) => (i === patchIdx ? { PatchNode: { id: pOp.PatchNode.id, patch: { [k]: raw } } } : op)),
        }),
      };
    }
    return {
      mode: 'json',
      fieldLabel: 'Fields (JSON)',
      initial: JSON.stringify(pOp.PatchNode.patch, null, 2),
      apply: (raw) => {
        const parsed: unknown = JSON.parse(raw);
        if (!isJsonRecord(parsed)) throw new Error('Expected a JSON object.');
        return {
          ops: entry.ops.map((op, i) => (i === patchIdx ? { PatchNode: { id: pOp.PatchNode.id, patch: parsed } } : op)),
        };
      },
    };
  }

  return null;
}

/** Builds the `ConflictChoice` for `Keep mine`, rebasing action `expected_version` onto `serverVersion`. */
export function buildKeepMineChoice(entry: OutboxEntry): ConflictChoice {
  const sv = entry.conflict?.serverVersion;
  if (entry.action && typeof sv === 'number' && Number.isFinite(sv)) {
    const rebased = rebaseActionPayload(entry.action.payload, sv);
    if (rebased !== entry.action.payload) {
      return { merged: entry.ops, payload: rebased };
    }
  }
  return 'keep-mine';
}

/** Renders the interactive Sync & Queue popover/sheet body (`specs/offline.md` §§4.3, 5.4). */
export function renderSyncQueuePanel(
  root: HTMLElement,
  opts: WorkbenchTopbarSyncOptions & {
    readonly close: () => void;
    readonly signal: AbortSignal;
  },
): void {
  defineBadge();
  defineButton();
  defineIcon();
  const doc = root.ownerDocument;
  const now = opts.now ?? Date.now;
  const st = opts.state;

  const panel = doc.createElement('div');
  panel.className = 'imp-wb-sync-panel';
  panel.dataset['part'] = 'sync-queue-panel';

  const head = doc.createElement('div');
  head.className = 'imp-wb-sync-head';
  const headText = doc.createElement('div');
  headText.className = 'imp-wb-sync-head-text';
  const heading = doc.createElement('h2');
  heading.className = 'imp-wb-sync-title';
  heading.textContent = 'Sync & Queue';
  const subtitle = doc.createElement('p');
  subtitle.className = 'imp-wb-sync-sub';
  subtitle.dataset['part'] = 'sync-queue-status';
  headText.append(heading, subtitle);

  const headActions = doc.createElement('div');
  headActions.className = 'imp-wb-sync-head-actions';
  const retryBtn = doc.createElement('imp-button') as ImpButton;
  retryBtn.size = 'sm';
  retryBtn.variant = 'ghost';
  retryBtn.dataset['action'] = 'sync-retry-now';
  retryBtn.textContent = 'Retry now';
  retryBtn.addEventListener('click', () => {
    if (opts.signal.aborted) return;
    st.retryNow();
  }, { signal: opts.signal });

  const closeBtn = doc.createElement('button');
  closeBtn.type = 'button';
  closeBtn.className = 'imp-wb-icon-btn imp-wb-sync-close';
  closeBtn.dataset['action'] = 'sync-close';
  closeBtn.setAttribute('aria-label', 'Close Sync & Queue');
  const closeIcon = doc.createElement('imp-icon') as ImpIcon;
  closeIcon.name = 'x';
  closeIcon.size = 'sm';
  closeIcon.setAttribute('aria-hidden', 'true');
  closeBtn.appendChild(closeIcon);
  closeBtn.addEventListener('click', () => opts.close(), { signal: opts.signal });
  headActions.append(retryBtn, closeBtn);
  head.append(headText, headActions);

  const degradedEl = doc.createElement('p');
  degradedEl.className = 'imp-wb-sync-note';
  degradedEl.dataset['part'] = 'sync-storage-degraded';
  degradedEl.textContent = 'Offline persistence is unavailable across reloads.';
  degradedEl.hidden = true;

  const feedbackEl = doc.createElement('p');
  feedbackEl.className = 'imp-wb-sync-note';
  feedbackEl.dataset['part'] = 'sync-queue-notice';
  feedbackEl.setAttribute('role', 'status');
  feedbackEl.setAttribute('aria-live', 'polite');
  feedbackEl.hidden = true;

  const listEl = doc.createElement('div');
  listEl.className = 'imp-wb-sync-list';
  listEl.dataset['part'] = 'sync-queue-list';
  attachKeyboardScrollAnchor(listEl, { signal: opts.signal });

  panel.append(head, degradedEl, feedbackEl, listEl);
  root.replaceChildren(panel);

  let editingId: string | null = null;
  let editDraft = '';
  let editError = '';
  let confirmDrop: {
    readonly id: string;
    readonly kind: 'cancel' | 'restore' | 'take-server';
    readonly dependents: readonly string[];
  } | null = null;
  let notice = '';
  const busyIds = new Set<string>();

  const setNotice = (msg: string): void => {
    notice = msg;
    feedbackEl.textContent = msg;
    feedbackEl.hidden = !msg;
  };

  const mkBtn = (
    label: string,
    action: string,
    variant: ImpButton['variant'],
    onClick: () => void,
    tone?: ImpButton['tone'],
    disabled = false,
  ): ImpButton => {
    const b = doc.createElement('imp-button') as ImpButton;
    b.size = 'sm';
    b.variant = variant;
    if (tone) b.tone = tone;
    b.disabled = disabled;
    b.dataset['action'] = action;
    b.textContent = label;
    b.addEventListener('click', (ev) => {
      ev.stopPropagation();
      if (!opts.signal.aborted && !b.disabled) onClick();
    }, { signal: opts.signal });
    return b;
  };

  const runCancel = async (entry: OutboxEntry, cascade: boolean, restore: boolean): Promise<void> => {
    const id = entry.clientOpId;
    if (busyIds.has(id)) return;
    const deps = collectOutboxDependents(st.outbox.peek(), id);
    if (deps.length > 0 && !cascade) {
      confirmDrop = { id, kind: restore ? 'restore' : 'cancel', dependents: deps };
      render();
      return;
    }
    busyIds.add(id);
    setNotice('');
    render();
    try {
      let restored = false;
      if (restore && opts.onRestoreDraft) {
        restored = Boolean(await opts.onRestoreDraft(entry));
        if (!restored) {
          setNotice('Could not restore draft; queued item kept.');
          return;
        }
      }
      const res = await st.cancelQueued(id, cascade ? { cascade: true } : undefined);
      if (!res.ok) {
        if (res.reason === 'has_dependents') {
          confirmDrop = { id, kind: restore ? 'restore' : 'cancel', dependents: res.dependents ?? [] };
        } else if (res.reason === 'already_sending') {
          setNotice('Already sending \u2014 cannot cancel.');
        }
        return;
      }
      confirmDrop = null;
      if (editingId === id) editingId = null;
      if (restored) {
        setNotice('Draft restored.');
        opts.onNotify?.('Draft restored', 'neutral');
      } else if (res.cancelled.length > 1) {
        setNotice(`Cancelled ${res.cancelled.length} queued items.`);
      }
    } catch (err) {
      setNotice(err instanceof Error ? err.message : String(err));
    } finally {
      busyIds.delete(id);
      if (!opts.signal.aborted) render();
    }
  };

  const runTakeServer = async (entry: OutboxEntry, dropDependents: boolean): Promise<void> => {
    const id = entry.clientOpId;
    if (busyIds.has(id)) return;
    busyIds.add(id);
    setNotice('');
    confirmDrop = null;
    render();
    try {
      if (dropDependents) {
        const deps = collectOutboxDependents(st.outbox.peek(), id).reverse();
        for (const depId of deps) {
          const dep = st.outbox.peek().find((e) => e.clientOpId === depId);
          if (!dep) continue;
          if (dep.status === 'queued') await st.cancelQueued(depId, { cascade: true, force: true });
          else if (dep.status === 'conflict') await st.resolveConflict(depId, 'take-server');
          else if (dep.status === 'failed' || dep.status === 'unknown') st.dismissOp(depId);
        }
      }
      await st.resolveConflict(id, 'take-server');
    } catch (err) {
      setNotice(err instanceof Error ? err.message : String(err));
    } finally {
      busyIds.delete(id);
      if (!opts.signal.aborted) render();
    }
  };

  const runSaveEdit = async (entry: OutboxEntry, spec: EditableOutboxSpec): Promise<void> => {
    const id = entry.clientOpId;
    if (busyIds.has(id)) return;
    let built: ReturnType<EditableOutboxSpec['apply']>;
    try {
      built = spec.apply(editDraft, entry.conflict?.serverVersion);
    } catch (err) {
      editError = err instanceof Error ? err.message : 'Invalid value.';
      render();
      return;
    }
    editError = '';
    setNotice('');
    busyIds.add(id);
    try {
      if (entry.status === 'queued') {
        const res = await st.editQueued(id, {
          ops: built.ops,
          ...(built.payload ? { payload: built.payload } : {}),
          ...(built.label !== undefined ? { label: built.label } : {}),
        });
        if (!res.ok) {
          setNotice(res.reason === 'already_sending' ? 'Already sending \u2014 cannot edit.' : 'Item is no longer queued.');
        }
        editingId = null;
      } else if (entry.status === 'conflict') {
        editingId = null;
        render();
        await st.resolveConflict(id, {
          merged: built.ops,
          ...(built.payload ? { payload: built.payload } : {}),
        });
      } else if (entry.status === 'failed') {
        const next = await st.enqueue({
          door: entry.door,
          ops: built.ops,
          ...(entry.dependsOn.length > 0 ? { dependsOn: entry.dependsOn } : {}),
          ...(entry.preconditions.length > 0 ? { preconditions: entry.preconditions } : {}),
          ...(entry.action ? { action: { kind: entry.action.kind, payload: built.payload ?? entry.action.payload } } : {}),
          ...(entry.blobRefs?.length ? { blobRefs: entry.blobRefs } : {}),
          ...(entry.mergePolicy ? { mergePolicy: entry.mergePolicy } : {}),
          ...(entry.quiet !== undefined ? { quiet: entry.quiet } : {}),
          ...((built.label ?? entry.label) !== undefined ? { label: built.label ?? entry.label } : {}),
        });
        for (const dep of st.outbox.peek()) {
          if (dep.status === 'queued' && dep.attempts === 0 && dep.dependsOn.includes(id)) {
            await st.editQueued(dep.clientOpId, {
              dependsOn: dep.dependsOn.map((d) => (d === id ? next.clientOpId : d)),
            }).catch(() => undefined);
          }
        }
        st.dismissOp(id);
        editingId = null;
      }
    } catch (err) {
      setNotice(err instanceof Error ? err.message : String(err));
    } finally {
      busyIds.delete(id);
      if (!opts.signal.aborted) render();
    }
  };

  const render = (): void => {
    if (opts.signal.aborted) return;
    const sync = st.sync.peek();
    const outbox = st.outbox.peek();
    const nowMs = now();
    const chip = formatSyncChipState(sync, nowMs);
    subtitle.textContent = sync.authRequired
      ? 'Session expired \u00b7 sign in to resume syncing'
      : chip
        ? chip.tooltip
        : 'Connected \u00b7 up to date';
    degradedEl.hidden = sync.storageDegraded !== true;
    feedbackEl.textContent = notice;
    feedbackEl.hidden = !notice;

    const active = outbox.filter((e) => e.status !== 'acked');
    const visible = active.filter((e) => !e.quiet || isAttentionStatus(e.status));
    const quietCount = active.length - visible.length;
    const hasPending = active.some((e) => e.status === 'queued');
    retryBtn.hidden = !hasPending;
    retryBtn.disabled = sync.phase !== 'live' || sync.authRequired === true;
    retryBtn.title = retryBtn.disabled ? UNAVAILABLE_OFFLINE : 'Retry queued changes now';

    if (visible.length === 0) {
      const empty = doc.createElement('p');
      empty.className = 'imp-wb-sync-empty';
      empty.dataset['part'] = 'sync-queue-empty';
      empty.textContent = quietCount > 0
        ? `${quietCount} background update${quietCount === 1 ? '' : 's'} queued.`
        : 'No queued changes.';
      listEl.replaceChildren(empty);
      return;
    }

    const prevEditCard = editingId
      ? Array.from(listEl.children).find((el): el is HTMLElement =>
          el instanceof HTMLElement && el.dataset['opId'] === editingId && el.dataset['editKey'] !== undefined)
      : undefined;
    const items: HTMLElement[] = [];
    for (const entry of visible) {
      const id = entry.clientOpId;
      const busy = busyIds.has(id);
      if (editingId === id && prevEditCard && prevEditCard.dataset['editKey'] === `${entry.status}|${busy ? 1 : 0}|${editError}`) {
        items.push(prevEditCard);
        continue;
      }
      const card = doc.createElement('div');
      card.className = 'imp-wb-sync-item';
      card.dataset['part'] = 'sync-queue-item';
      card.dataset['opId'] = id;
      card.dataset['status'] = entry.status;

      const top = doc.createElement('div');
      top.className = 'imp-wb-sync-item-top';
      const badge = doc.createElement('imp-badge') as ImpBadge;
      badge.size = 'sm';
      badge.variant = 'soft';
      badge.dataset['part'] = 'sync-item-badge';
      if (entry.status === 'queued') {
        badge.tone = 'neutral';
        badge.textContent = 'Queued';
      } else if (entry.status === 'inflight') {
        badge.tone = 'accent';
        badge.textContent = 'Sending\u2026';
      } else if (entry.status === 'conflict' || entry.status === 'unknown') {
        badge.tone = 'warn';
        badge.textContent = 'Needs review';
      } else {
        badge.tone = 'danger';
        badge.textContent = 'Failed';
      }
      const title = doc.createElement('span');
      title.className = 'imp-wb-sync-item-title';
      title.textContent = describeOutboxEntry(entry);
      const time = doc.createElement('span');
      time.className = 'imp-wb-sync-item-time';
      const rel = formatRelativeTime(entry.createdAt, { now: nowMs, style: 'narrow' });
      time.textContent = rel === MISSING_VALUE ? '' : rel;
      top.append(badge, title, time);
      card.appendChild(top);

      const deps = collectOutboxDependents(outbox, id);
      if (deps.length > 0) {
        const depNote = doc.createElement('p');
        depNote.className = 'imp-wb-sync-item-meta';
        depNote.textContent = `${deps.length} dependent item${deps.length === 1 ? '' : 's'} waiting`;
        card.appendChild(depNote);
      }

      if (entry.status === 'conflict' && entry.conflict) {
        const reason = doc.createElement('p');
        reason.className = 'imp-wb-sync-item-meta';
        reason.textContent = `${entry.conflict.reason} (server v${entry.conflict.serverVersion})`;
        card.appendChild(reason);
        const rows = buildConflictDiffRows(entry);
        if (rows.length > 0) {
          const diff = doc.createElement('dl');
          diff.className = 'imp-wb-sync-diff';
          diff.dataset['part'] = 'sync-conflict-diff';
          for (const r of rows) {
            const dt = doc.createElement('dt');
            dt.textContent = r.field;
            const dd = doc.createElement('dd');
            dd.textContent = `Yours: ${r.local} \u00b7 Server: ${r.server}`;
            diff.append(dt, dd);
          }
          card.appendChild(diff);
        }
      } else if (entry.error?.message) {
        const errEl = doc.createElement('p');
        errEl.className = 'imp-wb-sync-item-meta';
        errEl.dataset['part'] = 'sync-item-error';
        errEl.textContent = entry.error.message;
        card.appendChild(errEl);
      } else if (entry.status === 'unknown') {
        const unkEl = doc.createElement('p');
        unkEl.className = 'imp-wb-sync-item-meta';
        unkEl.textContent = 'Delivery outcome is uncertain. Check status before retrying.';
        card.appendChild(unkEl);
      }

      const spec = getEditableSpec(entry);
      const canRestore = Boolean(opts.onRestoreDraft && (opts.canRestoreDraft ? opts.canRestoreDraft(entry) : false));

      if (editingId === id && spec) {
        card.dataset['editKey'] = `${entry.status}|${busy ? 1 : 0}|${editError}`;
        const editInputId = `${SYNC_QUEUE_POPOVER_ID}-edit`;
        const form = doc.createElement('div');
        form.className = 'imp-wb-sync-edit';
        form.dataset['part'] = 'sync-edit-form';
        const lbl = doc.createElement('label');
        lbl.className = 'imp-wb-sync-item-meta';
        lbl.htmlFor = editInputId;
        lbl.textContent = spec.fieldLabel;
        const ta = doc.createElement('textarea');
        ta.id = editInputId;
        ta.className = 'imp-wb-sync-textarea';
        ta.dataset['part'] = 'sync-edit-input';
        ta.rows = spec.mode === 'json' ? 4 : 2;
        ta.value = editDraft;
        ta.setAttribute('aria-label', spec.fieldLabel);
        ta.addEventListener('input', () => { editDraft = ta.value; }, { signal: opts.signal });
        ta.addEventListener('keydown', (ev: KeyboardEvent) => {
          if (ev.key === 'Escape') {
            ev.preventDefault();
            ev.stopPropagation();
            editingId = null;
            editError = '';
            render();
          } else if (ev.key === 'Enter' && (ev.metaKey || ev.ctrlKey)) {
            ev.preventDefault();
            void runSaveEdit(entry, spec);
          }
        }, { signal: opts.signal });
        form.append(lbl, ta);
        if (editError) {
          const ee = doc.createElement('p');
          ee.className = 'imp-wb-sync-note';
          ee.setAttribute('role', 'alert');
          ee.textContent = editError;
          form.appendChild(ee);
        }
        const eActs = doc.createElement('div');
        eActs.className = 'imp-wb-sync-actions';
        eActs.append(
          mkBtn(entry.status === 'queued' ? 'Save' : 'Save & retry', 'sync-edit-save', 'primary', () => {
            void runSaveEdit(entry, spec);
          }, undefined, busy),
          mkBtn('Cancel', 'sync-edit-cancel', 'ghost', () => {
            editingId = null;
            editError = '';
            render();
          }, undefined, busy),
        );
        form.appendChild(eActs);
        card.appendChild(form);
      } else if (confirmDrop && confirmDrop.id === id) {
        const cd = confirmDrop;
        const n = cd.dependents.length;
        const box = doc.createElement('div');
        box.className = 'imp-wb-sync-confirm';
        box.dataset['part'] = 'sync-cascade-confirm';
        box.setAttribute('role', 'alert');
        const prompt = doc.createElement('p');
        prompt.className = 'imp-wb-sync-item-meta';
        prompt.textContent = cd.kind === 'take-server'
          ? `Take server version? ${n} dependent item${n === 1 ? '' : 's'} depend on this change.`
          : `Cancel this and ${n} dependent item${n === 1 ? '' : 's'}?`;
        const cActs = doc.createElement('div');
        cActs.className = 'imp-wb-sync-actions';
        if (cd.kind === 'take-server') {
          cActs.append(
            mkBtn(`Drop all (${n + 1})`, 'sync-confirm-cascade', 'danger', () => { void runTakeServer(entry, true); }, undefined, busy),
            mkBtn('Drop only this', 'sync-confirm-single', 'secondary', () => { void runTakeServer(entry, false); }, undefined, busy),
          );
        } else {
          cActs.append(
            mkBtn(`Cancel ${n + 1} items`, 'sync-confirm-cascade', 'danger', () => {
              void runCancel(entry, true, cd.kind === 'restore');
            }, undefined, busy),
          );
        }
        cActs.append(mkBtn('Keep', 'sync-confirm-keep', 'ghost', () => { confirmDrop = null; render(); }, undefined, busy));
        box.append(prompt, cActs);
        card.appendChild(box);
      } else {
        const acts = doc.createElement('div');
        acts.className = 'imp-wb-sync-actions';
        if (entry.status === 'queued' && entry.attempts === 0 && !entry.needsProbe) {
          if (spec) {
            acts.appendChild(mkBtn('Edit', 'sync-edit', 'ghost', () => {
              editingId = id;
              editDraft = spec.initial;
              editError = '';
              render();
              listEl.querySelector<HTMLTextAreaElement>('[data-part="sync-edit-input"]')?.focus({ preventScroll: true });
            }, undefined, busy));
          }
          if (canRestore) {
            acts.appendChild(mkBtn('Restore to draft', 'sync-restore-draft', 'ghost', () => {
              void runCancel(entry, false, true);
            }, undefined, busy));
          }
          acts.appendChild(mkBtn('Cancel', 'sync-cancel', 'ghost', () => {
            void runCancel(entry, false, false);
          }, 'danger', busy));
        } else if (entry.status === 'conflict') {
          acts.appendChild(mkBtn('Keep mine', 'sync-keep-mine', 'secondary', () => {
            setNotice('');
            void st.resolveConflict(id, buildKeepMineChoice(entry)).catch((err: unknown) => {
              if (!opts.signal.aborted) setNotice(err instanceof Error ? err.message : String(err));
            });
          }, undefined, busy));
          acts.appendChild(mkBtn('Take server', 'sync-take-server', 'ghost', () => {
            if (deps.length > 0) {
              confirmDrop = { id, kind: 'take-server', dependents: deps };
              render();
            } else {
              void runTakeServer(entry, false);
            }
          }, undefined, busy));
          if (spec) {
            acts.appendChild(mkBtn('Edit & retry', 'sync-edit-retry', 'outline', () => {
              editingId = id;
              editDraft = spec.initial;
              editError = '';
              render();
              listEl.querySelector<HTMLTextAreaElement>('[data-part="sync-edit-input"]')?.focus({ preventScroll: true });
            }, undefined, busy));
          }
        } else if (entry.status === 'unknown') {
          const off = sync.phase !== 'live' || sync.authRequired === true;
          const chk = mkBtn('Check status', 'sync-check-status', 'secondary', () => {
            busyIds.add(id);
            setNotice('');
            render();
            void st.checkUnknown(id).catch((err: unknown) => {
              setNotice(err instanceof Error ? err.message : String(err));
            }).finally(() => {
              busyIds.delete(id);
              if (!opts.signal.aborted) render();
            });
          }, undefined, busy || off);
          if (off) chk.title = UNAVAILABLE_OFFLINE;
          acts.appendChild(chk);
          const retryOff = off && entry.door === 'one-way';
          const rBtn = mkBtn('Retry', 'sync-retry-unknown', 'outline', () => {
            setNotice('');
            void st.retryUnknown(id).catch((err: unknown) => {
              if (!opts.signal.aborted) setNotice(err instanceof Error ? err.message : String(err));
            });
          }, undefined, busy || retryOff);
          if (retryOff) rBtn.title = UNAVAILABLE_OFFLINE;
          acts.appendChild(rBtn);
          acts.appendChild(mkBtn('Discard', 'sync-discard', 'ghost', () => {
            st.dismissOp(id);
          }, 'danger', busy));
        } else if (entry.status === 'failed') {
          if (spec) {
            const editOff = (sync.phase !== 'live' || sync.authRequired === true) && entry.door === 'one-way';
            const erBtn = mkBtn('Edit & retry', 'sync-edit-retry', 'outline', () => {
              editingId = id;
              editDraft = spec.initial;
              editError = '';
              render();
              listEl.querySelector<HTMLTextAreaElement>('[data-part="sync-edit-input"]')?.focus({ preventScroll: true });
            }, undefined, busy || editOff);
            if (editOff) erBtn.title = UNAVAILABLE_OFFLINE;
            acts.appendChild(erBtn);
          }
          if (canRestore) {
            acts.appendChild(mkBtn('Restore to draft', 'sync-restore-draft', 'ghost', () => {
              busyIds.add(id);
              render();
              void Promise.resolve(opts.onRestoreDraft!(entry)).then((ok) => {
                if (ok) {
                  st.dismissOp(id);
                  setNotice('Draft restored.');
                } else {
                  setNotice('Could not restore draft; item kept.');
                }
              }).finally(() => {
                busyIds.delete(id);
                if (!opts.signal.aborted) render();
              });
            }, undefined, busy));
          }
          acts.appendChild(mkBtn('Discard', 'sync-discard', 'ghost', () => {
            st.dismissOp(id);
          }, 'danger', busy));
        }
        if (acts.childNodes.length > 0) card.appendChild(acts);
      }
      items.push(card);
    }
    const activeTa = prevEditCard && typeof HTMLTextAreaElement !== 'undefined'
      && doc.activeElement instanceof HTMLTextAreaElement && prevEditCard.contains(doc.activeElement)
      ? doc.activeElement
      : null;
    if (items.length === listEl.children.length && items.every((el, i) => listEl.children[i] === el)) return;
    listEl.replaceChildren(...items);
    if (activeTa?.isConnected && doc.activeElement !== activeTa) activeTa.focus({ preventScroll: true });
  };

  let lastOutbox: readonly OutboxEntry[] | null = null;
  let lastSyncKey = '';
  const stop = effect(() => {
    const s = st.sync.value;
    const ob = st.outbox.value;
    const sk = `${s.phase}|${s.authRequired ? 1 : 0}|${s.lastSyncedAt ?? ''}|${s.storageDegraded ? 1 : 0}|${s.visiblePendingCount ?? s.pendingCount}|${s.conflictCount}|${s.unknownCount}|${s.failedCount ?? 0}`;
    if (ob === lastOutbox && sk === lastSyncKey) return;
    lastOutbox = ob;
    lastSyncKey = sk;
    untrack(render);
  });
  opts.signal.addEventListener('abort', stop, { once: true });
}

export function selectTopStatusSlots(all: readonly ChromeSlotContribution[]): readonly ChromeSlotContribution[] {
  return [...all]
    .filter((s) => s.region === 'top-status')
    .sort((a, b) => a.order - b.order || a.id.localeCompare(b.id))
    .slice(0, MAX_TOP_STATUS_SLOTS);
}

export function attachBarRoving(
  container: HTMLElement,
  getButtons: () => readonly HTMLButtonElement[],
  signal: AbortSignal,
): () => void {
  const syncTabStops = (preferred?: HTMLButtonElement): void => {
    const buttons = getButtons();
    const enabled = buttons.filter((b) => !b.disabled && !b.hidden && !b.inert);
    const active = preferred && enabled.includes(preferred)
      ? preferred
      : enabled.find((b) => b.getAttribute('tabindex') === '0')
        ?? enabled.find((b) => b.getAttribute('tabindex') === null && b.tabIndex === 0)
        ?? enabled[0]
        ?? null;
    for (const btn of buttons) {
      const next = btn === active ? 0 : -1;
      const nextAttr = next === 0 ? '0' : '-1';
      if (btn.getAttribute('tabindex') !== nextAttr) btn.tabIndex = next;
    }
  };

  container.addEventListener('focusin', (ev) => {
    const btn = ev.target instanceof HTMLButtonElement ? ev.target : null;
    if (btn && getButtons().includes(btn) && !btn.disabled) syncTabStops(btn);
  }, { signal });

  container.addEventListener('keydown', (ev: KeyboardEvent) => {
    if (ev.ctrlKey || ev.metaKey || ev.altKey || ev.shiftKey) return;
    const vertical = container.dataset['orientation'] === 'vertical';
    const isPrev = vertical ? ev.key === 'ArrowUp' : ev.key === 'ArrowLeft';
    const isNext = vertical ? ev.key === 'ArrowDown' : ev.key === 'ArrowRight';
    if (!isPrev && !isNext && ev.key !== 'Home' && ev.key !== 'End') return;
    const cur = ev.target instanceof HTMLButtonElement ? ev.target : null;
    if (!cur || !getButtons().includes(cur)) return;
    const enabled = getButtons().filter((b) => !b.disabled && !b.hidden && !b.inert);
    if (enabled.length < 2) return;
    const idx = enabled.indexOf(cur);
    if (idx < 0) return;
    const rtl = !vertical && (container.ownerDocument.documentElement.dir === 'rtl' ||
      getComputedStyle(container).direction === 'rtl');
    let nextIdx = idx;
    if (ev.key === 'Home') nextIdx = 0;
    else if (ev.key === 'End') nextIdx = enabled.length - 1;
    else {
      const step = isNext !== rtl ? 1 : -1;
      nextIdx = (idx + step + enabled.length) % enabled.length;
    }
    const target = enabled[nextIdx];
    if (target && target !== cur) {
      ev.preventDefault();
      syncTabStops(target);
      target.focus();
    }
  }, { signal });

  return () => syncTabStops();
}

export function mountWorkbenchTopbar(root: HTMLElement, opts: WorkbenchTopbarOptions): void {
  defineIcon();

  const doc = root.ownerDocument;
  const bar = doc.createElement('div');
  bar.className = 'imp-wb-topbar';
  bar.dataset['widget'] = 'workbench.topbar';

  const titleEl = doc.createElement('nav');
  titleEl.className = 'imp-wb-topbar-title';
  titleEl.dataset['part'] = 'context-title';
  titleEl.setAttribute('aria-label', 'Breadcrumb');

  const crumbListEl = doc.createElement('ol');
  crumbListEl.className = 'imp-wb-breadcrumb-list';
  titleEl.appendChild(crumbListEl);

  const rightEl = doc.createElement('div');
  rightEl.className = 'imp-wb-topbar-right';

  const reloadBtn = doc.createElement('button');
  reloadBtn.type = 'button';
  reloadBtn.className = 'imp-wb-icon-btn imp-wb-reload-btn';
  reloadBtn.dataset['action'] = 'reload-ui';
  reloadBtn.setAttribute('aria-label', 'Refresh');
  reloadBtn.title = 'Refresh';

  const reloadIcon = doc.createElement('imp-icon') as ImpIcon;
  reloadIcon.name = 'refresh-cw';
  reloadIcon.size = 'md';
  reloadIcon.setAttribute('aria-hidden', 'true');

  const reloadPip = doc.createElement('span');
  reloadPip.className = 'imp-wb-slot-pip';
  reloadPip.dataset['part'] = 'update-indicator';
  reloadPip.setAttribute('aria-hidden', 'true');
  reloadPip.hidden = true;

  reloadBtn.append(reloadIcon, reloadPip);
  reloadBtn.addEventListener('click', (ev) => {
    ev.preventDefault();
    if (reloadBtn.disabled || reloadBtn.hidden) return;
    reloadBtn.disabled = true;
    reloadBtn.setAttribute('aria-busy', 'true');
    reloadBtn.dataset['loading'] = 'true';
    if (opts.onReload) {
      const res = opts.onReload();
      if (res && typeof res.then === 'function') {
        const reset = (): void => {
          if (!opts.signal.aborted) {
            reloadBtn.disabled = false;
            reloadBtn.removeAttribute('aria-busy');
            delete reloadBtn.dataset['loading'];
          }
        };
        void res.then((reloaded) => {
          if (reloaded === false) reset();
        }, reset);
      }
    } else {
      const source = ev.detail === 0 ? 'keyboard' : 'pointer';
      void opts.dispatcher.dispatch('workbench.reload', undefined, { source, target: reloadBtn });
    }
  }, { signal: opts.signal });

  let switcherBtn: HTMLButtonElement | null = null;
  if (opts.onOpenSwitcher) {
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.className = 'imp-wb-icon-btn imp-wb-switcher-btn';
    btn.dataset['action'] = 'open-instance-switcher';
    btn.setAttribute('aria-label', 'Switch server');
    btn.title = 'Switch server';
    const icon = doc.createElement('imp-icon') as ImpIcon;
    icon.name = 'chevrons-up-down';
    icon.size = 'md';
    icon.setAttribute('aria-hidden', 'true');
    btn.append(icon);
    btn.addEventListener('click', (ev) => {
      ev.preventDefault();
      opts.onOpenSwitcher?.();
    }, { signal: opts.signal });
    switcherBtn = btn;
  }

  const actionsEl = doc.createElement('div');
  actionsEl.className = 'imp-wb-topbar-actions';
  actionsEl.dataset['part'] = 'view-actions';
  actionsEl.setAttribute('role', 'toolbar');
  actionsEl.setAttribute('aria-label', 'Page actions');

  const tabsEl = doc.createElement('div');
  tabsEl.className = 'imp-wb-topbar-tabs';
  tabsEl.dataset['part'] = 'view-tabs';
  tabsEl.setAttribute('role', 'tablist');

  const statusEl = doc.createElement('div');
  statusEl.className = 'imp-wb-topbar-status';
  statusEl.dataset['part'] = 'top-status';
  statusEl.setAttribute('role', 'toolbar');
  statusEl.setAttribute('aria-label', 'Status');

  let feedbackBtn: HTMLButtonElement | null = null;
  let feedbackPip: HTMLSpanElement | null = null;
  let feedbackMounted = false;
  let feedbackPending = false;
  const fbOpts = opts.feedback;

  const syncFeedbackBusy = (): void => {
    if (!feedbackBtn || !fbOpts) return;
    const busy = feedbackPending || Boolean(fbOpts.opening?.peek());
    if (busy) feedbackBtn.setAttribute('aria-busy', 'true');
    else feedbackBtn.removeAttribute('aria-busy');
  };

  const ensureFeedbackButton = (): HTMLButtonElement => {
    if (feedbackBtn) return feedbackBtn;
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.id = FEEDBACK_BUTTON_ID;
    btn.className = 'imp-wb-icon-btn imp-wb-feedback-btn';
    btn.dataset['action'] = 'open-feedback';
    btn.dataset['part'] = 'feedback-trigger';
    btn.setAttribute('data-imp-preserve-overlays', '');
    btn.setAttribute('aria-haspopup', 'dialog');
    btn.setAttribute('aria-expanded', 'false');
    btn.setAttribute('aria-label', 'Send feedback');
    btn.title = 'Send feedback';

    const icon = makeFeedbackBugIcon(doc);
    icon.setAttribute('aria-hidden', 'true');

    const pip = doc.createElement('span');
    pip.className = 'imp-wb-slot-pip';
    pip.dataset['part'] = 'indicator';
    pip.setAttribute('aria-hidden', 'true');
    pip.hidden = true;

    const isFeedbackActive = (): boolean =>
      Boolean(fbOpts && feedbackMounted && !btn.disabled && !btn.hidden && fbOpts.enabled.peek() && !fbOpts.open.peek());

    const activateFeedback = (source: 'pointer' | 'keyboard'): void | PromiseLike<unknown> => {
      if (!fbOpts || !isFeedbackActive() || fbOpts.opening?.peek() || feedbackPending) return;
      const pending = fbOpts.onOpen
        ? fbOpts.onOpen(btn, source)
        : opts.dispatcher.dispatch('workbench.feedback.open', undefined, { source, target: btn });
      if (pending && typeof (pending as PromiseLike<unknown>).then === 'function') {
        feedbackPending = true;
        syncFeedbackBusy();
        const clearPending = (): void => {
          feedbackPending = false;
          syncFeedbackBusy();
        };
        void Promise.resolve(pending).then(clearPending, clearPending);
        return pending;
      }
      return undefined;
    };

    btn.append(icon, pip);
    attachFeedbackTriggerGuard({
      button: btn,
      isActive: isFeedbackActive,
      onActivate: activateFeedback,
      signal: opts.signal,
    });
    btn.addEventListener('click', (ev) => {
      ev.preventDefault();
      const source: 'pointer' | 'keyboard' = ev.detail === 0 ? 'keyboard' : 'pointer';
      void activateFeedback(source);
    }, { signal: opts.signal });

    feedbackBtn = btn;
    feedbackPip = pip;
    return btn;
  };

  if (switcherBtn) rightEl.append(statusEl, switcherBtn, reloadBtn);
  else rightEl.append(statusEl, reloadBtn);
  bar.append(titleEl, rightEl);
  root.replaceChildren(bar);

  interface MountedTopSlotEntry {
    readonly id: string;
    readonly getButton: () => HTMLButtonElement | null;
    readonly dispose: () => void;
  }

  let mounted: MountedTopSlotEntry[] = [];
  const syncRoving = attachBarRoving(
    statusEl,
    () => mounted.map((m) => m.getButton()).filter((b): b is HTMLButtonElement => b !== null),
    opts.signal,
  );

  const clearMounted = (): void => {
    for (const m of mounted) m.dispose();
    mounted = [];
    statusEl.replaceChildren();
  };

  const buildSlot = (slot: ChromeSlotContribution): MountedTopSlotEntry => {
    const slotAc = new AbortController();
    if (slot.mountWidget) {
      const host = doc.createElement('div');
      host.className = 'imp-wb-slot-host';
      host.dataset['slotHost'] = slot.id;
      host.dataset['plugin'] = slot.plugin;
      statusEl.append(host);
      let cleanup: (() => void) | null = null;
      const ret = slot.mountWidget(host, slotAc.signal);
      if (typeof ret === 'function') cleanup = ret;
      const resolvePrimaryBtn = (): HTMLButtonElement | null => {
        const btn = host.querySelector('button');
        if (btn instanceof HTMLButtonElement) {
          btn.dataset['slotId'] = slot.id;
          btn.dataset['plugin'] = slot.plugin;
          return btn;
        }
        return null;
      };
      const stopActive = effect(() => {
        const isActive = slot.action.kind === 'view' && opts.view.value === slot.action.viewId;
        const btn = resolvePrimaryBtn();
        if (btn) {
          btn.dataset['active'] = isActive ? 'true' : 'false';
          if (isActive) btn.setAttribute('aria-current', 'page');
          else btn.removeAttribute('aria-current');
        }
        host.dataset['active'] = isActive ? 'true' : 'false';
        syncRoving();
      });
      return {
        id: slot.id,
        getButton: resolvePrimaryBtn,
        dispose() {
          stopActive();
          slotAc.abort();
          try { cleanup?.(); } catch { /* ignore teardown error */ }
          host.remove();
        },
      };
    }

    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.id = `imp-wb-top-${slot.id.replace(/[^a-z0-9_-]/gi, '-')}`;
    btn.className = 'imp-wb-icon-btn';
    btn.dataset['slotId'] = slot.id;
    btn.dataset['plugin'] = slot.plugin;
    btn.setAttribute('aria-label', slot.ariaLabel);

    const icon = doc.createElement('imp-icon') as ImpIcon;
    icon.name = slot.icon;
    icon.size = 'md';
    icon.setAttribute('aria-hidden', 'true');

    const pip = doc.createElement('span');
    pip.className = 'imp-wb-slot-pip';
    pip.dataset['part'] = 'indicator';
    pip.setAttribute('aria-hidden', 'true');
    pip.hidden = true;

    btn.append(icon, pip);

    const tip = doc.createElement('imp-tooltip') as ImpTooltip;
    tip.setAttribute('anchor', btn.id);
    tip.setAttribute('placement', 'bottom-end');
    tip.setAttribute('text', slot.ariaLabel);

    let pop: ImpPopover | null = null;
    let popAc: AbortController | null = null;
    const closePop = (): void => {
      if (pop && pop.open) {
        pop.open = false;
        btn.focus();
      }
      popAc?.abort();
      popAc = null;
    };
    const openPop = (): void => {
      if (!slot.renderPopover || btn.disabled) return;
      if (!pop) {
        pop = doc.createElement('imp-popover') as ImpPopover;
        pop.trigger = 'manual';
        pop.placement = 'bottom-end';
        pop.anchor = btn;
        statusEl.append(pop);
      }
      popAc?.abort();
      popAc = new AbortController();
      const body = doc.createElement('div');
      slot.renderPopover(body, { close: closePop, signal: popAc.signal });
      pop.replaceChildren(body);
      pop.show(btn);
    };

    btn.addEventListener('click', (ev) => {
      ev.preventDefault();
      tip.removeAttribute('open');
      if (pop?.open) pop.open = false;
      if (slot.action.kind === 'view') {
        opts.navigateView(slot.action.viewId);
      } else {
        void opts.dispatcher.dispatch(slot.action.commandId, undefined, { source: 'pointer', target: btn });
      }
    }, { signal: slotAc.signal });

    if (slot.renderPopover) {
      btn.setAttribute('aria-haspopup', 'dialog');
      btn.addEventListener('keydown', (ev) => {
        if (ev.key === 'ArrowDown' && !ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey) {
          ev.preventDefault();
          openPop();
        }
      }, { signal: slotAc.signal });
    }

    let spriteEl: SVGSVGElement | null = null;
    const stopSlot = effect(() => {
      const ind = slot.indicator?.value ?? null;
      const isDisabled = slot.disabled?.value ?? false;
      const isActive = slot.action.kind === 'view' && opts.view.value === slot.action.viewId;
      btn.disabled = isDisabled;
      btn.dataset['active'] = isActive ? 'true' : 'false';
      if (isActive) btn.setAttribute('aria-current', 'page');
      else btn.removeAttribute('aria-current');

      const label = (ind?.ariaLabel || slot.ariaLabel).trim() || slot.id;
      const tipText = (ind?.tooltip || label).trim();
      btn.setAttribute('aria-label', label);
      tip.setAttribute('text', tipText);

      if (ind?.sprite) {
        const nextSprite = ind.sprite();
        nextSprite.setAttribute('aria-hidden', 'true');
        if (spriteEl) spriteEl.replaceWith(nextSprite);
        else btn.insertBefore(nextSprite, pip);
        spriteEl = nextSprite;
        icon.hidden = true;
      } else {
        spriteEl?.remove();
        spriteEl = null;
        icon.hidden = false;
      }

      if (ind?.glyph) {
        pip.hidden = false;
        pip.dataset['glyph'] = ind.glyph;
        pip.dataset['tone'] = ind.tone;
      } else {
        pip.hidden = true;
        delete pip.dataset['glyph'];
        delete pip.dataset['tone'];
      }
      syncRoving();
    });

    statusEl.append(btn, tip);
    return {
      id: slot.id,
      getButton: () => btn,
      dispose() {
        stopSlot();
        popAc?.abort();
        slotAc.abort();
        pop?.remove();
        tip.remove();
        btn.remove();
      },
    };
  };

  let lastCrumbSig = '';
  let crumbActions: Array<(() => void) | undefined> = [];
  const rootActionBtnId = `imp-wb-view-action-${++topbarActionSeq}`;
  let rootActionLi: HTMLLIElement | null = null;
  let rootActionBtn: HTMLButtonElement | null = null;
  let rootActionLabel: HTMLSpanElement | null = null;
  let rootActionDot: HTMLSpanElement | null = null;
  let rootActionSep: HTMLSpanElement | null = null;
  let currentRootAction: BreadcrumbAction | null = null;
  let currentLeafAction: BreadcrumbAction | null = null;
  let lastTriggerCb: ((trigger: HTMLButtonElement | null) => void) | undefined;
  let lastTriggerEl: HTMLButtonElement | null = null;

  const syncAttr = (el: HTMLElement, name: string, value: string | undefined): void => {
    if (value !== undefined && value !== '') {
      if (el.getAttribute(name) !== value) el.setAttribute(name, value);
    } else if (el.hasAttribute(name)) {
      el.removeAttribute(name);
    }
  };

  const notifyRootTrigger = (
    cb: ((trigger: HTMLButtonElement | null) => void) | undefined,
    el: HTMLButtonElement | null,
  ): void => {
    const prevCb = lastTriggerCb;
    const prevEl = lastTriggerEl;
    if (prevCb === cb && prevEl === el) return;
    lastTriggerCb = cb;
    lastTriggerEl = el;
    untrack(() => {
      if (prevCb && prevCb !== cb && prevEl !== null) prevCb(null);
      if (cb && (cb !== prevCb || el !== prevEl)) cb(el);
    });
  };

  const ensureRootActionNodes = (): void => {
    if (rootActionLi && rootActionBtn && rootActionLabel && rootActionDot && rootActionSep) return;
    const li = doc.createElement('li');
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.id = rootActionBtnId;
    btn.className = 'imp-wb-breadcrumb-link imp-wb-breadcrumb-trigger';
    btn.dataset['crumbIndex'] = '0';
    btn.dataset['viewAction'] = 'true';

    const lbl = doc.createElement('span');
    lbl.className = 'imp-wb-breadcrumb-label';

    const dot = doc.createElement('span');
    dot.className = 'imp-wb-breadcrumb-dot';
    dot.dataset['part'] = 'breadcrumb-indicator';
    dot.setAttribute('aria-hidden', 'true');
    dot.hidden = true;

    btn.append(lbl, dot);
    btn.addEventListener(
      'click',
      (ev) => {
        ev.preventDefault();
        currentRootAction?.onActivate(btn);
      },
      { signal: opts.signal },
    );

    const sep = doc.createElement('span');
    sep.className = 'imp-wb-breadcrumb-sep';
    sep.setAttribute('aria-hidden', 'true');
    sep.textContent = '›';

    li.appendChild(btn);
    rootActionLi = li;
    rootActionBtn = btn;
    rootActionLabel = lbl;
    rootActionDot = dot;
    rootActionSep = sep;
  };

  const buildCrumbNodes = (list: readonly BreadcrumbSegment[], startIdx: number): HTMLLIElement[] => {
    const nodes: HTMLLIElement[] = [];
    for (let i = startIdx; i < list.length; i++) {
      const seg = list[i]!;
      const isLast = i === list.length - 1;
      const li = doc.createElement('li');
      li.className = isLast
        ? 'imp-wb-breadcrumb-item imp-wb-breadcrumb-leaf'
        : i === 0
          ? 'imp-wb-breadcrumb-item imp-wb-breadcrumb-root'
          : 'imp-wb-breadcrumb-item imp-wb-breadcrumb-mid';

      const tooltip = (seg.title || seg.label).trim();
      if (!isLast && seg.onActivate) {
        const btn = doc.createElement('button');
        btn.type = 'button';
        btn.className = 'imp-wb-breadcrumb-link';
        btn.dataset['part'] = i === 0 ? 'breadcrumb-parent' : 'breadcrumb-ancestor';
        btn.dataset['crumbIndex'] = String(i);
        btn.textContent = seg.label;
        btn.title = `Back to ${tooltip}`;
        const idx = i;
        btn.addEventListener(
          'click',
          (ev) => {
            ev.preventDefault();
            crumbActions[idx]?.();
          },
          { signal: opts.signal },
        );
        li.appendChild(btn);
      } else if (isLast) {
        const leafAct = seg.action;
        const cur = doc.createElement(leafAct ? 'button' : 'span');
        if (leafAct) {
          const btn = cur as HTMLButtonElement;
          btn.type = 'button';
          btn.className = 'imp-wb-breadcrumb-link imp-wb-breadcrumb-current imp-wb-breadcrumb-toggle';
          btn.dataset['crumbIndex'] = String(i);
          btn.addEventListener(
            'click',
            (ev) => {
              ev.preventDefault();
              currentLeafAction?.onActivate(btn);
            },
            { signal: opts.signal },
          );
        } else {
          cur.className = 'imp-wb-breadcrumb-current';
        }
        cur.dataset['part'] = 'breadcrumb-current';
        cur.setAttribute('aria-current', 'page');
        cur.textContent = seg.label;
        if (!leafAct && list.length > 1) cur.title = tooltip;
        li.appendChild(cur);
        if (seg.meta) {
          const metaEl = doc.createElement('span');
          metaEl.className = 'imp-wb-breadcrumb-meta';
          metaEl.dataset['part'] = 'breadcrumb-meta';
          metaEl.textContent = seg.meta;
          li.appendChild(metaEl);
        }
      } else {
        const span = doc.createElement('span');
        span.className = 'imp-wb-breadcrumb-text';
        span.textContent = seg.label;
        span.title = tooltip;
        li.appendChild(span);
      }

      if (!isLast) {
        const sep = doc.createElement('span');
        sep.className = 'imp-wb-breadcrumb-sep';
        sep.setAttribute('aria-hidden', 'true');
        sep.textContent = '›';
        li.appendChild(sep);
      }
      nodes.push(li);
    }
    return nodes;
  };

  const floorPos = (raw: number | undefined): number =>
    typeof raw === 'number' && Number.isFinite(raw) && raw >= 1 ? Math.floor(raw) : 0;

  const badgeActionByBtn = new WeakMap<HTMLButtonElement, BreadcrumbBadgeAction>();

  const focusCrumbFallback = (li: HTMLElement): void => {
    const fallback = li.children[0] as HTMLElement | undefined;
    if (fallback && fallback.tagName === 'BUTTON' && !fallback.hidden && typeof fallback.focus === 'function') {
      fallback.focus({ preventScroll: true });
    }
  };

  const applyCrumbBadge = (
    li: HTMLElement,
    existing: HTMLElement | null,
    beforeEl: Element | null,
    part: string,
    className: string,
    tone: 'accent' | 'warn',
    variant: 'soft' | 'solid',
    text: string,
    aria: string,
    action?: BreadcrumbBadgeAction,
  ): HTMLElement | null => {
    if (!text) {
      if (existing) {
        if (existing.tagName === 'BUTTON') {
          badgeActionByBtn.delete(existing as HTMLButtonElement);
          if (doc.activeElement === existing) focusCrumbFallback(li);
          const pill = existing.children[0] as ImpBadge | undefined;
          if (pill && pill.textContent !== '') pill.textContent = '';
          syncAttr(existing, 'aria-pressed', undefined);
          syncAttr(existing, 'data-focus-key', undefined);
          if (existing.title) existing.title = '';
        } else if (existing.textContent !== '') {
          existing.textContent = '';
        }
        if (!existing.hidden) existing.hidden = true;
        existing.removeAttribute('aria-label');
      }
      return existing;
    }
    const wantBtn = Boolean(action);
    const wantTag = wantBtn ? 'BUTTON' : 'IMP-BADGE';
    let host = existing;
    if (!host || host.tagName !== wantTag) {
      const prev = host;
      const wasFocused = Boolean(prev && doc.activeElement === prev);
      if (prev?.tagName === 'BUTTON') badgeActionByBtn.delete(prev as HTMLButtonElement);
      defineBadge();
      const pill = doc.createElement('imp-badge') as ImpBadge;
      pill.className = className;
      pill.tone = tone;
      pill.variant = variant;
      pill.size = 'sm';
      if (wantBtn) {
        pill.setAttribute('aria-hidden', 'true');
        const btn = doc.createElement('button');
        btn.type = 'button';
        btn.className = 'imp-wb-breadcrumb-badge-btn';
        btn.dataset['part'] = part;
        btn.dataset['tone'] = tone;
        btn.appendChild(pill);
        btn.addEventListener(
          'click',
          (ev) => {
            ev.preventDefault();
            badgeActionByBtn.get(btn)?.onActivate(btn);
          },
          { signal: opts.signal },
        );
        host = btn;
      } else {
        pill.dataset['part'] = part;
        host = pill;
      }
      const ref = prev ?? beforeEl;
      if (ref) li.insertBefore(host, ref);
      else li.appendChild(host);
      if (wasFocused) {
        if (wantBtn && typeof host.focus === 'function') host.focus({ preventScroll: true });
        else focusCrumbFallback(li);
      }
      prev?.remove();
    }
    const pill = (wantBtn ? host.children[0] : host) as ImpBadge;
    if (pill.tone !== tone) pill.tone = tone;
    if (pill.variant !== variant) pill.variant = variant;
    if (pill.textContent !== text) pill.textContent = text;
    const wantAria = action?.ariaLabel || aria;
    if (host.getAttribute('aria-label') !== wantAria) host.setAttribute('aria-label', wantAria);
    if (wantBtn && action) {
      badgeActionByBtn.set(host as HTMLButtonElement, action);
      syncAttr(host, 'aria-pressed', typeof action.pressed === 'boolean' ? String(action.pressed) : undefined);
      syncAttr(host, 'data-focus-key', action.focusKey);
      const wantTitle = (action.title || wantAria).trim();
      if (host.title !== wantTitle) host.title = wantTitle;
    }
    if (host.hidden) host.hidden = false;
    return host;
  };

  const syncCrumbBadge = (
    li: HTMLElement | null,
    rawCount: number | undefined,
    rawMentions?: number,
    badgeAction?: BreadcrumbBadgeAction,
    mentionBadgeAction?: BreadcrumbBadgeAction,
  ): void => {
    if (!li) return;
    const total = floorPos(rawCount);
    const rawM = floorPos(rawMentions);
    const mentions = rawCount === undefined ? rawM : Math.min(rawM, total);
    const other = rawCount === undefined ? 0 : total - mentions;
    let mentionBadge: HTMLElement | null = null;
    let badge: HTMLElement | null = null;
    let beforeEl: Element | null = null;
    for (let i = 0; i < li.children.length; i++) {
      const ch = li.children[i] as HTMLElement;
      const part = ch.dataset?.['part'];
      if (part === 'breadcrumb-mention-badge') mentionBadge = ch;
      else if (part === 'breadcrumb-badge') badge = ch;
      else if (!beforeEl && (part === 'breadcrumb-meta' || ch.className === 'imp-wb-breadcrumb-sep')) beforeEl = ch;
    }
    const mPressed = mentionBadgeAction?.pressed === true;
    const mText = mentions > 0 ? `@${formatNavBadgeCount(mentions)}` : (mPressed ? '@0' : '');
    const mAria = `${mentions} unread ${mentions === 1 ? 'mention' : 'mentions'}`;
    applyCrumbBadge(
      li, mentionBadge, badge ?? beforeEl,
      'breadcrumb-mention-badge', 'imp-wb-breadcrumb-badge imp-wb-breadcrumb-mention',
      'warn', 'solid', mText, mAria, mentionBadgeAction,
    );
    const uPressed = badgeAction?.pressed === true;
    const uText = other > 0 ? formatNavBadgeCount(other) : (uPressed ? '0' : '');
    const uAria = `${other}${mentions > 0 ? ' other' : ''} unread`;
    applyCrumbBadge(
      li, badge, beforeEl,
      'breadcrumb-badge', 'imp-wb-breadcrumb-badge',
      'accent', uPressed ? 'solid' : 'soft', uText, uAria, badgeAction,
    );
  };

  const crumbSig = (s: BreadcrumbSegment, isLast: boolean): string =>
    `${s.label}\0${s.title ?? ''}\0${s.meta ?? ''}\0${!isLast && s.onActivate ? 1 : 0}\0${isLast && s.action ? 1 : 0}`;

  const syncLeafAction = (li: HTMLElement | null, seg: BreadcrumbSegment): void => {
    const act = seg.action ?? null;
    currentLeafAction = act;
    const btn = (li?.children[0] as HTMLButtonElement | undefined) ?? null;
    if (!act || !btn || btn.tagName !== 'BUTTON') return;
    syncAttr(btn, 'aria-pressed', typeof act.pressed === 'boolean' ? String(act.pressed) : undefined);
    syncAttr(btn, 'aria-haspopup', act.hasPopup);
    syncAttr(btn, 'aria-expanded', typeof act.expanded === 'boolean' ? String(act.expanded) : undefined);
    syncAttr(btn, 'aria-controls', act.controls);
    syncAttr(btn, 'aria-label', act.ariaLabel);
    syncAttr(btn, 'data-focus-key', act.focusKey);
    const wantTitle = (act.title || seg.title || seg.label).trim();
    if (btn.title !== wantTitle) btn.title = wantTitle;
  };

  const renderBreadcrumbs = (rawSegments: readonly BreadcrumbSegment[], fallbackTitle: string): void => {
    const list: readonly BreadcrumbSegment[] =
      rawSegments.length > 0 ? rawSegments : [{ label: fallbackTitle }];
    crumbActions = list.map((s) => s.onActivate);
    const rootSeg = list[0]!;
    const rootAction = rootSeg.action ?? null;

    if (rootAction) {
      ensureRootActionNodes();
      const li = rootActionLi!;
      const btn = rootActionBtn!;
      const lbl = rootActionLabel!;
      const dot = rootActionDot!;
      const sep = rootActionSep!;
      currentRootAction = rootAction;

      // Update the root action button in place so live state/tail updates preserve DOM identity & focus.
      const isOnly = list.length === 1;
      const wantLiClass = isOnly
        ? 'imp-wb-breadcrumb-item imp-wb-breadcrumb-leaf'
        : 'imp-wb-breadcrumb-item imp-wb-breadcrumb-root';
      if (li.className !== wantLiClass) li.className = wantLiClass;
      const wantPart = isOnly ? 'breadcrumb-current' : 'breadcrumb-parent';
      if (btn.dataset['part'] !== wantPart) btn.dataset['part'] = wantPart;
      syncAttr(btn, 'aria-current', isOnly ? 'page' : undefined);
      if (lbl.textContent !== rootSeg.label) lbl.textContent = rootSeg.label;
      syncAttr(btn, 'aria-haspopup', rootAction.hasPopup);
      syncAttr(
        btn,
        'aria-expanded',
        typeof rootAction.expanded === 'boolean' ? (rootAction.expanded ? 'true' : 'false') : undefined,
      );
      syncAttr(btn, 'aria-controls', rootAction.controls);
      syncAttr(btn, 'aria-label', rootAction.ariaLabel);
      syncAttr(btn, 'data-focus-key', rootAction.focusKey);
      const wantTitle = (rootAction.title || rootSeg.title || rootSeg.label).trim();
      if (btn.title !== wantTitle) btn.title = wantTitle;
      const showInd = rootAction.indicator === true;
      const indCount = typeof rootAction.indicatorCount === 'number' && Number.isFinite(rootAction.indicatorCount)
        ? Math.max(0, Math.floor(rootAction.indicatorCount))
        : undefined;
      const rawIndMentions = floorPos(rootAction.indicatorMentions);
      const indMentions = indCount !== undefined ? Math.min(rawIndMentions, indCount) : rawIndMentions;
      const showMentionInd = showInd && indMentions > 0;
      if (dot.hidden !== !showInd) dot.hidden = !showInd;
      const dotText = showMentionInd ? '@' : '';
      if (dot.textContent !== dotText) dot.textContent = dotText;
      syncAttr(dot, 'data-kind', showMentionInd ? 'mention' : (showInd ? 'unread' : undefined));
      btn.toggleAttribute('data-has-indicator', showInd);
      btn.toggleAttribute('data-has-mention-indicator', showMentionInd);
      syncAttr(btn, 'data-indicator-count', indCount !== undefined ? String(indCount) : undefined);
      syncAttr(btn, 'data-indicator-mentions', indMentions > 0 ? String(indMentions) : undefined);

      if (!isOnly && sep.parentNode !== li) li.appendChild(sep);
      else if (isOnly && sep.parentNode === li) sep.remove();

      const tailSig = `A\x01${list.slice(1).map((s, j) => crumbSig(s, j + 1 === list.length - 1)).join('\x01')}`;
      if (tailSig !== lastCrumbSig || crumbListEl.firstElementChild !== li) {
        lastCrumbSig = tailSig;
        titleEl.dataset['depth'] = String(list.length);
        const tail = buildCrumbNodes(list, 1);
        if (crumbListEl.firstElementChild !== li) {
          crumbListEl.replaceChildren(li, ...tail);
        } else {
          while (li.nextSibling) li.nextSibling.remove();
          if (tail.length > 0) crumbListEl.append(...tail);
        }
      }
      if (isOnly) {
        currentLeafAction = null;
        syncCrumbBadge(
          li,
          rootAction.badgeCount ?? rootSeg.badge,
          rootAction.mentionBadgeCount ?? rootSeg.mentionBadge,
          rootAction.badgeAction ?? rootSeg.badgeAction,
          rootAction.mentionBadgeAction ?? rootSeg.mentionBadgeAction,
        );
      } else {
        syncCrumbBadge(li, 0, 0);
        const leafLi = (crumbListEl.children[crumbListEl.children.length - 1] as HTMLElement | undefined) ?? null;
        const leafSeg = list[list.length - 1]!;
        syncLeafAction(leafLi, leafSeg);
        syncCrumbBadge(
          leafLi,
          leafSeg.badge,
          leafSeg.mentionBadge,
          leafSeg.badgeAction ?? leafSeg.action?.badgeAction,
          leafSeg.mentionBadgeAction ?? leafSeg.action?.mentionBadgeAction,
        );
      }
      if (titleEl.dataset['rootAction'] !== 'true') titleEl.dataset['rootAction'] = 'true';
      notifyRootTrigger(rootAction.onTriggerChange, btn);
      return;
    }

    currentRootAction = null;
    if (titleEl.dataset['rootAction'] !== undefined) delete titleEl.dataset['rootAction'];
    const sig = `P\x01${list.map((s, idx) => crumbSig(s, idx === list.length - 1)).join('\x01')}`;
    if (sig !== lastCrumbSig) {
      lastCrumbSig = sig;
      titleEl.dataset['depth'] = String(list.length);
      crumbListEl.replaceChildren(...buildCrumbNodes(list, 0));
    }
    const leafLi = (crumbListEl.children[crumbListEl.children.length - 1] as HTMLElement | undefined) ?? null;
    const leafSeg = list[list.length - 1]!;
    syncLeafAction(leafLi, leafSeg);
    syncCrumbBadge(
      leafLi,
      leafSeg.badge,
      leafSeg.mentionBadge,
      leafSeg.badgeAction ?? leafSeg.action?.badgeAction,
      leafSeg.mentionBadgeAction ?? leafSeg.action?.mentionBadgeAction,
    );
    notifyRootTrigger(undefined, null);
  };

  interface MountedViewActionEntry {
    readonly key: string;
    readonly btn: HTMLButtonElement;
    readonly icon: ImpIcon;
    readonly pip: HTMLSpanElement;
    spec: TopbarViewAction;
    lastCb: ((trigger: HTMLButtonElement | null) => void) | undefined;
    lastEl: HTMLButtonElement | null;
  }

  let mountedActions: MountedViewActionEntry[] = [];
  let currentHasUpdate = false;
  const syncReloadVisibility = (): void => {
    const hasViewRefresh = mountedActions.some(
      (entry) => entry.spec.icon === 'refresh-cw' || entry.spec.id === 'refresh',
    );
    // Avoid rendering two adjacent `refresh-cw` icons (view-local refresh + shell reload-ui)
    // when the active view owns its refresh action and no UI update is waiting to reload.
    reloadBtn.hidden = hasViewRefresh && !currentHasUpdate;
  };
  const syncActionsRoving = attachBarRoving(
    actionsEl,
    () => mountedActions.map((m) => m.btn),
    opts.signal,
  );

  const notifyActionTrigger = (
    entry: MountedViewActionEntry,
    cb: ((trigger: HTMLButtonElement | null) => void) | undefined,
    el: HTMLButtonElement | null,
  ): void => {
    const prevCb = entry.lastCb;
    const prevEl = entry.lastEl;
    if (prevCb === cb && prevEl === el) return;
    entry.lastCb = cb;
    entry.lastEl = el;
    untrack(() => {
      if (prevCb && prevCb !== cb && prevEl !== null) prevCb(null);
      if (cb && (cb !== prevCb || el !== prevEl)) cb(el);
    });
  };

  const clearMountedActions = (): void => {
    for (const entry of mountedActions) {
      notifyActionTrigger(entry, undefined, null);
      entry.btn.remove();
    }
    mountedActions = [];
    if (actionsEl.parentNode === rightEl) actionsEl.remove();
    syncReloadVisibility();
  };

  const renderViewActions = (viewId: string, list: readonly TopbarViewAction[]): void => {
    if (list.length === 0) {
      if (mountedActions.length > 0 || actionsEl.parentNode === rightEl) clearMountedActions();
      return;
    }
    const prevByKey = new Map<string, MountedViewActionEntry>();
    for (const entry of mountedActions) prevByKey.set(entry.key, entry);
    const nextEntries: MountedViewActionEntry[] = [];
    const seenKeys = new Set<string>();

    for (const spec of list) {
      const key = `${viewId}\0${spec.id}`;
      if (seenKeys.has(key)) continue;
      seenKeys.add(key);
      let entry = prevByKey.get(key);
      if (!entry) {
        const btn = doc.createElement('button');
        btn.type = 'button';
        btn.className = 'imp-wb-icon-btn imp-wb-view-action-btn';
        const icon = doc.createElement('imp-icon') as ImpIcon;
        icon.size = 'md';
        icon.setAttribute('aria-hidden', 'true');
        const pip = doc.createElement('span');
        pip.className = 'imp-wb-slot-pip';
        pip.dataset['part'] = 'action-indicator';
        pip.setAttribute('aria-hidden', 'true');
        pip.hidden = true;
        btn.append(icon, pip);
        const created: MountedViewActionEntry = {
          key,
          btn,
          icon,
          pip,
          spec,
          lastCb: undefined,
          lastEl: null,
        };
        btn.addEventListener('click', (ev) => {
          ev.preventDefault();
          if (btn.disabled || btn.hidden || created.spec.disabled || created.spec.loading) return;
          created.spec.onActivate(btn);
        }, { signal: opts.signal });
        entry = created;
      } else {
        prevByKey.delete(key);
        entry.spec = spec;
      }

      const { btn, icon, pip } = entry;
      if (icon.name !== spec.icon) icon.name = spec.icon;
      btn.dataset['viewActionId'] = spec.id;
      syncAttr(btn, 'data-action', spec.action);
      syncAttr(btn, 'data-part', spec.part);
      const label = spec.ariaLabel.trim() || spec.id;
      syncAttr(btn, 'aria-label', label);
      const wantTitle = (spec.title || label).trim();
      if (btn.title !== wantTitle) btn.title = wantTitle;
      const isLoading = spec.loading === true;
      const isDisabled = spec.disabled === true;
      // Keep loading-only actions focusable (aria-disabled + click guard) so keyboard/pointer
      // activation does not drop focus to <body> while an action is in flight.
      btn.disabled = isDisabled;
      syncAttr(btn, 'aria-busy', isLoading ? 'true' : undefined);
      syncAttr(btn, 'aria-disabled', isLoading && !isDisabled ? 'true' : undefined);
      if (isLoading) btn.dataset['loading'] = 'true';
      else delete btn.dataset['loading'];
      const isActive = spec.active === true || spec.pressed === true;
      btn.dataset['active'] = isActive ? 'true' : 'false';
      syncAttr(
        btn,
        'aria-pressed',
        typeof spec.pressed === 'boolean' ? (spec.pressed ? 'true' : 'false') : undefined,
      );
      syncAttr(btn, 'aria-haspopup', spec.hasPopup);
      syncAttr(
        btn,
        'aria-expanded',
        typeof spec.expanded === 'boolean' ? (spec.expanded ? 'true' : 'false') : undefined,
      );
      syncAttr(btn, 'aria-controls', spec.controls);
      pip.hidden = spec.indicator !== true;
      nextEntries.push(entry);
    }

    for (const stale of prevByKey.values()) {
      notifyActionTrigger(stale, undefined, null);
      stale.btn.remove();
    }

    const orderChanged =
      nextEntries.length !== mountedActions.length
      || nextEntries.some((e, i) => mountedActions[i] !== e);
    mountedActions = nextEntries;
    syncReloadVisibility();
    if (orderChanged) {
      actionsEl.replaceChildren(...nextEntries.map((e) => e.btn));
    }
    if (actionsEl.parentNode !== rightEl) {
      rightEl.insertBefore(actionsEl, statusEl);
    }
    syncActionsRoving();
    for (const entry of nextEntries) {
      notifyActionTrigger(entry, entry.spec.onTriggerChange, entry.btn);
    }
  };

  interface MountedViewTabEntry {
    readonly key: string;
    readonly id: string;
    readonly btn: HTMLButtonElement;
    readonly labelEl: HTMLSpanElement;
    readonly countEl: HTMLSpanElement;
  }

  let mountedTabs: MountedViewTabEntry[] = [];
  let currentViewTabs: TopbarViewTabs | null = null;
  let lastTabsViewId = '';
  let lastSelectedTabKey = '';
  let pendingTabReveal = false;
  const syncTabsRoving = attachBarRoving(
    tabsEl,
    () => mountedTabs.map((t) => t.btn),
    opts.signal,
  );

  const syncTabsFade = (): void => {
    if (tabsEl.parentNode !== bar) return;
    const clientW = tabsEl.clientWidth ?? 0;
    const scrollW = tabsEl.scrollWidth ?? 0;
    if (clientW <= 0 || scrollW <= clientW + 1) {
      tabsEl.removeAttribute('data-fade-start');
      tabsEl.removeAttribute('data-fade-end');
      return;
    }
    const start = Math.abs(tabsEl.scrollLeft ?? 0);
    const end = scrollW - clientW - start;
    tabsEl.toggleAttribute('data-fade-start', start > 1);
    tabsEl.toggleAttribute('data-fade-end', end > 1);
  };

  const revealTab = (btn: HTMLButtonElement | null): void => {
    if (!btn || tabsEl.parentNode !== bar) return;
    const clientW = tabsEl.clientWidth ?? 0;
    if (clientW <= 0) {
      pendingTabReveal = true;
      return;
    }
    pendingTabReveal = false;
    if ((tabsEl.scrollWidth ?? 0) > clientW + 1) {
      btn.scrollIntoView?.({ block: 'nearest', inline: 'nearest', behavior: 'instant' });
    }
    syncTabsFade();
  };

  let tabsPointerActive = false;
  tabsEl.addEventListener('scroll', syncTabsFade, { passive: true, signal: opts.signal });
  tabsEl.addEventListener('pointerdown', () => { tabsPointerActive = true; }, { passive: true, signal: opts.signal });
  tabsEl.addEventListener('pointerup', () => { tabsPointerActive = false; }, { passive: true, signal: opts.signal });
  tabsEl.addEventListener('pointercancel', () => { tabsPointerActive = false; }, { passive: true, signal: opts.signal });
  tabsEl.addEventListener('keydown', () => { tabsPointerActive = false; }, { signal: opts.signal });
  tabsEl.addEventListener('focusin', (ev) => {
    const fromPointer = tabsPointerActive;
    tabsPointerActive = false;
    const entry = mountedTabs.find((t) => t.btn === ev.target);
    // Avoid scrolling a partially visible tab out from under the pointer between pointerdown and click;
    // selection change reveals it after click, while keyboard focus reveals immediately.
    if (!entry || (fromPointer && !entry.btn.matches?.(':focus-visible'))) return;
    revealTab(entry.btn);
  }, { signal: opts.signal });
  const tabsRo = typeof ResizeObserver === 'function'
    ? new ResizeObserver(() => {
        if (pendingTabReveal && currentViewTabs) {
          const sel = mountedTabs.find((t) => t.id === currentViewTabs?.value)?.btn ?? null;
          revealTab(sel);
        } else {
          syncTabsFade();
        }
      })
    : null;
  tabsRo?.observe(tabsEl);

  let tabsMeasureRaf: number | null = null;
  let pendingTabsResetScroll = false;
  let pendingTabsRevealBtn: HTMLButtonElement | null = null;
  const cancelTabsMeasure = (): void => {
    if (tabsMeasureRaf !== null) {
      doc.defaultView?.cancelAnimationFrame?.(tabsMeasureRaf);
      tabsMeasureRaf = null;
    }
    pendingTabsResetScroll = false;
    pendingTabsRevealBtn = null;
  };
  opts.signal.addEventListener('abort', cancelTabsMeasure, { once: true });

  const clearMountedTabs = (): void => {
    cancelTabsMeasure();
    currentViewTabs = null;
    lastTabsViewId = '';
    lastSelectedTabKey = '';
    pendingTabReveal = false;
    if (mountedTabs.length > 0) {
      mountedTabs = [];
      tabsEl.replaceChildren();
    }
    tabsEl.removeAttribute('data-fade-start');
    tabsEl.removeAttribute('data-fade-end');
    if (tabsEl.parentNode === bar) tabsEl.remove();
    if (bar.dataset['hasTabs'] !== undefined) delete bar.dataset['hasTabs'];
  };

  const renderViewTabs = (viewId: string, tabs: TopbarViewTabs | null, depth: number): void => {
    if (!tabs || tabs.items.length === 0 || depth > 1) {
      clearMountedTabs();
      return;
    }
    currentViewTabs = tabs;
    syncAttr(tabsEl, 'aria-label', tabs.ariaLabel.trim() || 'View sections');
    const prevByKey = new Map<string, MountedViewTabEntry>();
    for (const entry of mountedTabs) prevByKey.set(entry.key, entry);
    const nextEntries: MountedViewTabEntry[] = [];
    const seenKeys = new Set<string>();
    let selectedBtn: HTMLButtonElement | null = null;

    for (const item of tabs.items) {
      const key = `${viewId}\0${item.id}`;
      if (seenKeys.has(key)) continue;
      seenKeys.add(key);
      let entry = prevByKey.get(key);
      if (!entry) {
        const btn = doc.createElement('button');
        btn.type = 'button';
        btn.className = 'imp-wb-topbar-tab';
        btn.setAttribute('role', 'tab');
        btn.dataset['tabId'] = item.id;
        const labelEl = doc.createElement('span');
        labelEl.className = 'imp-wb-topbar-tab-label';
        const countEl = doc.createElement('span');
        countEl.className = 'imp-wb-topbar-tab-count';
        countEl.hidden = true;
        btn.append(labelEl, countEl);
        const itemId = item.id;
        btn.addEventListener('click', (ev) => {
          ev.preventDefault();
          currentViewTabs?.onChange(itemId);
        }, { signal: opts.signal });
        entry = { key, id: itemId, btn, labelEl, countEl };
      } else {
        prevByKey.delete(key);
      }

      if (entry.labelEl.textContent !== item.label) entry.labelEl.textContent = item.label;
      if (item.count !== undefined && item.count !== '') {
        if (entry.countEl.textContent !== item.count) entry.countEl.textContent = item.count;
        entry.countEl.hidden = false;
      } else {
        entry.countEl.hidden = true;
      }
      const selected = item.id === tabs.value;
      syncAttr(entry.btn, 'aria-selected', selected ? 'true' : 'false');
      entry.btn.dataset['active'] = selected ? 'true' : 'false';
      if (selected) selectedBtn = entry.btn;
      nextEntries.push(entry);
    }

    for (const stale of prevByKey.values()) stale.btn.remove();
    const orderChanged =
      nextEntries.length !== mountedTabs.length
      || nextEntries.some((e, i) => mountedTabs[i] !== e);
    mountedTabs = nextEntries;
    if (orderChanged) {
      tabsEl.replaceChildren(...nextEntries.map((e) => e.btn));
    }
    if (tabsEl.parentNode !== bar) {
      bar.insertBefore(tabsEl, rightEl);
    }
    if (bar.dataset['hasTabs'] !== 'true') bar.dataset['hasTabs'] = 'true';
    const focusInside = nextEntries.some((e) => e.btn === doc.activeElement);
    if (!focusInside && selectedBtn) {
      for (const e of nextEntries) {
        const next = e.btn === selectedBtn ? 0 : -1;
        if (e.btn.getAttribute('tabindex') !== (next === 0 ? '0' : '-1')) e.btn.tabIndex = next;
      }
    } else {
      syncTabsRoving();
    }
    const viewChanged = viewId !== lastTabsViewId;
    const selectedKey = selectedBtn ? `${viewId}\0${tabs.value}` : '';
    const selectionChanged = selectedKey !== lastSelectedTabKey;
    lastTabsViewId = viewId;
    lastSelectedTabKey = selectedKey;
    const raf = doc.defaultView?.requestAnimationFrame;
    if (typeof raf === 'function') {
      if (viewChanged) pendingTabsResetScroll = true;
      if ((viewChanged || selectionChanged) && selectedBtn) pendingTabsRevealBtn = selectedBtn;
      if (tabsMeasureRaf === null) {
        tabsMeasureRaf = raf.call(doc.defaultView, () => {
          tabsMeasureRaf = null;
          const resetScroll = pendingTabsResetScroll;
          const targetBtn = pendingTabsRevealBtn;
          pendingTabsResetScroll = false;
          pendingTabsRevealBtn = null;
          if (opts.signal.aborted || tabsEl.parentNode !== bar) return;
          if (resetScroll && tabsEl.scrollLeft) tabsEl.scrollLeft = 0;
          if (targetBtn && targetBtn.parentNode === tabsEl) revealTab(targetBtn);
          else syncTabsFade();
        });
      }
    } else {
      if (viewChanged && tabsEl.scrollLeft) tabsEl.scrollLeft = 0;
      if ((viewChanged || selectionChanged) && selectedBtn) {
        revealTab(selectedBtn);
      } else {
        syncTabsFade();
      }
    }
  };

  const stopTitle = effect(() => {
    const v = opts.view.value;
    const fallback = opts.getViewTitle?.(v) ?? VIEW_TITLES[v] ?? 'Impromptu';
    const rawSegments = opts.breadcrumbs?.value ?? [];
    renderBreadcrumbs(rawSegments, fallback);
  });

  const stopViewActions = opts.viewActions
    ? effect(() => {
        const v = opts.view.value;
        const list = opts.viewActions!.value;
        untrack(() => renderViewActions(v, list));
      })
    : null;

  const stopViewTabs = opts.viewTabs
    ? effect(() => {
        const v = opts.view.value;
        const tabs = opts.viewTabs!.value;
        const depth = Math.max(1, opts.breadcrumbs?.value.length ?? 1);
        untrack(() => renderViewTabs(v, tabs, depth));
      })
    : null;

  // Isolated from stopTitle so reactive update-ready state changes never rebuild breadcrumbs or disturb focus.
  const stopUpdate = effect(() => {
    const hasUpdate = Boolean(opts.updateAvailable?.value?.trim());
    currentHasUpdate = hasUpdate;
    const label = hasUpdate ? 'Reload to update' : 'Refresh';
    syncAttr(reloadBtn, 'aria-label', label);
    if (reloadBtn.title !== label) reloadBtn.title = label;
    reloadPip.hidden = !hasUpdate;
    if (hasUpdate) {
      reloadBtn.dataset['updateReady'] = 'true';
    } else {
      delete reloadBtn.dataset['updateReady'];
    }
    syncReloadVisibility();
  });

  // Fixed trailing feedback trigger: stays anchored rightmost immediately after reloadBtn,
  // and detaches cleanly when feedback is disabled or unconfigured.
  const stopFeedback = fbOpts
    ? effect(() => {
        const enabled = fbOpts.enabled.value;
        const isOpen = fbOpts.open.value;
        const isOpening = Boolean(fbOpts.opening?.value);
        const queued = fbOpts.queuedCount?.value ?? 0;
        const chord = fbOpts.chord?.value.trim() ?? '';
        if (!enabled) {
          if (feedbackMounted && feedbackBtn) {
            feedbackBtn.remove();
            feedbackMounted = false;
          }
          return;
        }
        const btn = ensureFeedbackButton();
        const ariaLabel = queued > 0 ? `Send feedback (${queued} queued)` : 'Send feedback';
        btn.setAttribute('aria-label', ariaLabel);
        btn.title = chord ? `${ariaLabel} (${chord})` : ariaLabel;
        btn.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
        if (isOpen) {
          btn.setAttribute('aria-controls', FEEDBACK_DIALOG_ID);
          btn.dataset['active'] = 'true';
        } else {
          btn.removeAttribute('aria-controls');
          btn.dataset['active'] = 'false';
        }
        if (isOpening || feedbackPending) btn.setAttribute('aria-busy', 'true');
        else btn.removeAttribute('aria-busy');
        if (feedbackPip) feedbackPip.hidden = queued <= 0;
        if (!feedbackMounted || btn.parentNode !== rightEl) {
          rightEl.append(btn);
          feedbackMounted = true;
        }
      })
    : null;

  // Quiet shell-owned offline/sync status chip + Sync & Queue popover (specs/offline.md).
  // Kept outside [data-part="top-status"] so MAX_TOP_STATUS_SLOTS stays reserved for plugins, and
  // detached when healthy so #pane-topbar keeps zero extra chrome or DOM children.
  const syncOpts = opts.sync;
  let syncBtn: HTMLButtonElement | null = null;
  let syncIcon: ImpIcon | null = null;
  let syncFullEl: HTMLSpanElement | null = null;
  let syncCompactEl: HTMLSpanElement | null = null;
  let syncBadgeEl: HTMLSpanElement | null = null;
  let syncPop: ImpPopover | null = null;
  let syncPopAc: AbortController | null = null;
  let syncTickTimer: ReturnType<typeof setInterval> | null = null;
  const syncNowTick = signal(0);
  const syncOpenSig = signal(false);
  const clearSyncTick = (): void => {
    if (syncTickTimer !== null) {
      clearInterval(syncTickTimer);
      syncTickTimer = null;
    }
  };
  const closeSyncPop = (): void => {
    if (syncPop?.open) syncPop.open = false;
    syncPopAc?.abort();
    syncPopAc = null;
    if (syncOpenSig.peek()) syncOpenSig.value = false;
  };
  const ensureSyncBtn = (): HTMLButtonElement => {
    if (syncBtn) return syncBtn;
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.className = 'imp-wb-sync-chip';
    btn.dataset['part'] = 'sync-chip';
    btn.dataset['action'] = 'open-sync-queue';
    btn.setAttribute('aria-haspopup', 'dialog');
    btn.setAttribute('aria-expanded', 'false');
    const ic = doc.createElement('imp-icon') as ImpIcon;
    ic.name = 'wifi-off';
    ic.size = 'sm';
    ic.setAttribute('aria-hidden', 'true');
    const full = doc.createElement('span');
    full.className = 'imp-wb-sync-label-full';
    const compact = doc.createElement('span');
    compact.className = 'imp-wb-sync-label-compact';
    const badge = doc.createElement('span');
    badge.className = 'imp-wb-sync-badge';
    badge.hidden = true;
    btn.append(ic, full, compact, badge);

    const openSyncPop = (): void => {
      if (!syncOpts || opts.signal.aborted) return;
      if (!syncPop) {
        syncPop = doc.createElement('imp-popover') as ImpPopover;
        syncPop.id = SYNC_QUEUE_POPOVER_ID;
        syncPop.className = 'imp-wb-sync-popover';
        syncPop.trigger = 'manual';
        syncPop.placement = 'bottom-end';
        syncPop.setAttribute('role', 'dialog');
        syncPop.setAttribute('aria-label', 'Sync & Queue');
        syncPop.addEventListener('imp-close', () => {
          syncPopAc?.abort();
          syncPopAc = null;
          if (syncOpenSig.peek()) syncOpenSig.value = false;
        }, { signal: opts.signal });
        (doc.body ?? bar).appendChild(syncPop);
      }
      syncPop.anchor = btn;
      syncPopAc?.abort();
      syncPopAc = new AbortController();
      renderSyncQueuePanel(syncPop, {
        ...syncOpts,
        close: () => {
          closeSyncPop();
          if (btn.isConnected && !btn.hidden) btn.focus({ preventScroll: true });
        },
        signal: syncPopAc.signal,
      });
      syncOpenSig.value = true;
      if (typeof syncPop.show === 'function') syncPop.show(btn);
      else syncPop.open = true;
    };

    btn.addEventListener('click', (ev) => {
      ev.preventDefault();
      if (syncOpenSig.peek() || syncPop?.open) closeSyncPop();
      else openSyncPop();
    }, { signal: opts.signal });
    btn.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (ev.key === 'ArrowDown' && !ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey) {
        ev.preventDefault();
        if (!syncOpenSig.peek()) openSyncPop();
      }
    }, { signal: opts.signal });

    syncBtn = btn;
    syncIcon = ic;
    syncFullEl = full;
    syncCompactEl = compact;
    syncBadgeEl = badge;
    return btn;
  };
  const stopSync = syncOpts
    ? effect(() => {
        const s = syncOpts.state.sync.value;
        void syncNowTick.value;
        const isOpen = syncOpenSig.value;
        const hideReview = syncOpts.hideReview?.value === true;
        const nowMs = (syncOpts.now ?? Date.now)();
        const rawView = formatSyncChipState(s, nowMs);
        const view = hideReview && rawView?.kind === 'review'
          ? formatSyncChipState({ ...s, conflictCount: 0, unknownCount: 0, failedCount: 0 }, nowMs)
          : rawView;
        if (view?.needsTick) {
          if (syncTickTimer === null) {
            syncTickTimer = setInterval(() => {
              if (!opts.signal.aborted) syncNowTick.value = syncNowTick.peek() + 1;
            }, SYNC_CHIP_TICK_MS);
            (syncTickTimer as { unref?(): void }).unref?.();
          }
        } else {
          clearSyncTick();
        }
        if (!view && !isOpen) {
          delete bar.dataset['hasSync'];
          delete bar.dataset['syncCompactIcon'];
          if (syncBtn) {
            syncBtn.hidden = true;
            if (syncBtn.parentNode) syncBtn.remove();
          }
          return;
        }
        const btn = ensureSyncBtn();
        btn.hidden = false;
        bar.dataset['hasSync'] = 'true';
        const shown: SyncChipView = (isOpen ? rawView : view) ?? {
          kind: 'syncing',
          tone: 'neutral',
          icon: 'refresh-cw',
          fullLabel: 'Synced',
          compactLabel: 'Synced',
          badgeCount: 0,
          ariaLabel: 'Synced. Close Sync & Queue',
          tooltip: 'Synced',
          spinning: false,
          needsTick: false,
        };
        btn.dataset['kind'] = shown.kind;
        btn.dataset['tone'] = shown.tone;
        btn.dataset['spinning'] = shown.spinning ? 'true' : 'false';
        if (shown.compactLabel.length === 0) {
          btn.dataset['compactIcon'] = 'true';
          bar.dataset['syncCompactIcon'] = 'true';
        } else {
          delete btn.dataset['compactIcon'];
          delete bar.dataset['syncCompactIcon'];
        }
        syncAttr(btn, 'aria-label', shown.ariaLabel);
        if (btn.title !== shown.tooltip) btn.title = shown.tooltip;
        syncAttr(btn, 'aria-expanded', isOpen ? 'true' : 'false');
        syncAttr(btn, 'aria-controls', isOpen ? SYNC_QUEUE_POPOVER_ID : undefined);
        if (syncIcon && syncIcon.name !== shown.icon) syncIcon.name = shown.icon;
        if (syncFullEl && syncFullEl.textContent !== shown.fullLabel) syncFullEl.textContent = shown.fullLabel;
        if (syncCompactEl && syncCompactEl.textContent !== shown.compactLabel) syncCompactEl.textContent = shown.compactLabel;
        if (syncBadgeEl) {
          const bTxt = formatNavBadgeCount(shown.badgeCount);
          syncBadgeEl.hidden = !bTxt;
          if (syncBadgeEl.textContent !== bTxt) syncBadgeEl.textContent = bTxt;
        }
        const anchor = actionsEl.parentNode === rightEl ? actionsEl : statusEl;
        if (btn.parentNode !== rightEl || btn.nextSibling !== anchor) {
          rightEl.insertBefore(btn, anchor);
        }
      })
    : null;

  const stopSlots = effect(() => {
    const next = selectTopStatusSlots(opts.slots.value);
    untrack(() => {
      clearMounted();
      mounted = next.map(buildSlot);
      syncRoving();
    });
  });

  opts.signal.addEventListener('abort', () => {
    stopTitle();
    stopViewActions?.();
    stopViewTabs?.();
    stopUpdate();
    stopFeedback?.();
    stopSync?.();
    clearSyncTick();
    closeSyncPop();
    syncPop?.remove();
    syncPop = null;
    stopSlots();
    tabsRo?.disconnect();
    currentRootAction = null;
    currentLeafAction = null;
    notifyRootTrigger(undefined, null);
    clearMountedActions();
    clearMountedTabs();
    clearMounted();
  }, { once: true });
}
