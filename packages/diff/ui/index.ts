// packages/diff/ui/index.ts — Thin lazy entry for Diff Mode (`diff.view`, `/?view=diff`).
// Keeps `diff_app.js` and the lazy `<imp-diff-view>` component strictly out of eager boot.
// Zero cross-plugin imports; zero `bottom-nav` chrome slots (specs/diff-mode.md).

import type { CommandSpec } from '@imp/core/dispatch';
import type { ImpClient } from '@imp/core/host/client';
import type { JsonValue } from '@imp/core/idb';
import type { KeyEngine } from '@imp/core/key';
import type { ReadonlySignal } from '@imp/core/reactive';
import type {
  CancelQueuedOptions,
  CancelQueuedResult,
  ConflictChoice,
  EditQueuedPatch,
  EditQueuedResult,
  InboundSyncEvent,
  MutateInput,
  OutboxActionExecutor,
  OutboxEntry,
  PluginSyncStatus,
  SyncStatus,
} from '@imp/core/state';
import type { WidgetContext, WidgetManifest, WidgetRegistry } from '@imp/core/widgets';

export interface DiffOfflineCachePartition {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly dbName: string;
}

export interface DiffPeekPageOptions {
  readonly instanceId?: string;
  readonly principalHash?: string;
  readonly storeId?: string;
  readonly allowStale?: boolean;
  readonly maxAgeMs?: number;
}

export interface DiffCachedPage<T = JsonValue> {
  readonly payload: T;
  readonly stale?: boolean;
  readonly fetchedAt?: number;
}

/** Minimal structural contract for the host-published partitioned offline page cache. */
export interface DiffOfflineCacheLike {
  readonly partition?: DiffOfflineCachePartition;
  peekPage?<T = JsonValue>(key: string, opts?: DiffPeekPageOptions): DiffCachedPage<T> | null;
  getPage<T = JsonValue>(key: string): Promise<DiffCachedPage<T> | null>;
  putPage(input: {
    readonly key: string;
    readonly scopeKey: string;
    readonly kind: 'snap';
    readonly payload: JsonValue;
    readonly asOfSeq?: number;
    readonly stale?: boolean;
  }): Promise<boolean>;
  deletePage?(key: string): Promise<void>;
  handleAuthRequired?(): Promise<void>;
}

export type DiffStoreDeltaEvent = Extract<InboundSyncEvent, { readonly kind: 'delta' | 'resync' }>;
export type DiffSubscribeStoreDelta = (
  listener: (ev: DiffStoreDeltaEvent) => void,
  signal?: AbortSignal,
) => () => void;

export interface DiffOutboxStateLike {
  readonly sync?: ReadonlySignal<SyncStatus | PluginSyncStatus>;
  readonly outbox?: ReadonlySignal<readonly OutboxEntry[]>;
  enqueue?(tx: MutateInput): Promise<OutboxEntry>;
  editQueued?(clientOpId: string, patch: EditQueuedPatch): Promise<EditQueuedResult>;
  cancelQueued?(clientOpId: string, opts?: CancelQueuedOptions): Promise<CancelQueuedResult>;
  resolveConflict?(clientOpId: string, choice: ConflictChoice): Promise<void>;
  checkUnknown?(clientOpId: string): Promise<OutboxEntry | undefined>;
  retryUnknown?(clientOpId: string): Promise<OutboxEntry | undefined>;
  dismissOp?(clientOpId: string): void;
  retryNow?(): void;
  registerActionExecutor?(kind: string, fn: OutboxActionExecutor, signal?: AbortSignal): () => void;
}

export interface DiffWidgetHost {
  readonly client?: Pick<ImpClient, 'fetch' | 'json' | 'resolveUrl' | 'fetchBlobObjectUrl' | 'baseUrl'>;
  readonly state?: DiffOutboxStateLike;
  readonly registerActionExecutor?: (kind: string, fn: OutboxActionExecutor, signal?: AbortSignal) => () => void;
  readonly signal?: AbortSignal;
  readonly view?: ReadonlySignal<string>;
  readonly offlineCache?: DiffOfflineCacheLike | null;
  readonly prefetch?: import('@imp/core/prefetch').PrefetchScheduler;
  readonly subscribeStoreDelta?: DiffSubscribeStoreDelta;
  readonly getStoreId?: () => string;
  readonly getViewerUserName?: () => string;
  readonly isExpensiveLink?: () => boolean;
  readonly loadingDelayMs?: number;
  readonly getSetting?: (path: string) => unknown;
  readonly getDraft?: (key: string) => string;
  readonly setDraft?: (key: string, text: string) => void;
  readonly clearDraft?: (key: string) => void;
  readonly navigate?: (params: Record<string, unknown>, opts?: { readonly replace?: boolean }) => void;
  readonly registerCommand?: (spec: CommandSpec, signal?: AbortSignal) => (() => void) | void;
  readonly keyEngine?: Pick<KeyEngine, 'chordsFor' | 'formatChord'> & Partial<Pick<KeyEngine, 'handleKeyDown'>>;
  readonly diffViewCssUrl?: string;
}

export interface DiffWorkbenchHost {
  readonly registerPlugin: (contribution: {
    readonly plugin: 'diff';
    readonly chrome?: readonly [];
  }) => () => void;
}

const p = 'diff' as const;
const k = 'diff.view' as const;
const r = [p, 'tasks'] as const;
const w = [p] as const;

export const DIFF_PLUGIN_NAME = p;
export const DIFF_WIDGET_KIND = k;

export const DIFF_VIEW_MANIFEST: WidgetManifest = {
  schemaVersion: 1,
  kind: k,
  title: 'Diff',
  description: 'Diff',
  icon: 'code',
  mode: 'module',
  slot: 'view',
  capabilities: {
    capabilities: ['ui.read', 'ui.navigate', 'state.read:diff', 'state.read:tasks', 'state.write:diff'] as const,
    reads: r,
    writes: w,
  },
};

let app: typeof import('./diff_app.js') | null = null;

export function registerWidgets(registry: WidgetRegistry, host?: DiffWidgetHost): void {
  const sig = host?.signal;
  const reg = host?.registerActionExecutor ?? host?.state?.registerActionExecutor?.bind(host.state);
  if (reg) {
    const run: OutboxActionExecutor = (e, c) => import('./diff_types.js').then((m) => m.runDiffOp(e, c, host?.client));
    for (const n of 'progress,comment.reply,comment.resolve,review.submit'.split(',')) reg(`diff.${n}`, run, sig);
  }
  registry.register(DIFF_VIEW_MANIFEST, {
    trust: 'first-party',
    replace: true,
    ...(sig ? { signal: sig } : {}),
    factory(root: HTMLElement, ctx: WidgetContext): void | Promise<void> {
      const go = (m: typeof import('./diff_app.js')): void => {
        if (!ctx.signal.aborted && !sig?.aborted) m.mountDiffView(root, ctx, host, Boolean(reg));
      };
      return app ? go(app) : import('./diff_app.js').then((m) => go((app = m)));
    },
  });
}

/** Registers Diff Mode with zero primary-nav (`bottom-nav`) slots (`nav = "none"`). */
export function registerWorkbenchPlugin(wb: DiffWorkbenchHost): () => void {
  return wb.registerPlugin({ plugin: p, chrome: [] });
}
