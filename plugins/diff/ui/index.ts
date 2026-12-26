// plugins/diff/ui/index.ts — Thin lazy entry for Diff Mode (`diff.view`, `/?view=diff`).
// Keeps `diff_app.js` and the lazy `<imp-diff-view>` component strictly out of eager boot.
// Zero cross-plugin imports; zero `bottom-nav` chrome slots (specs/diff-mode.md).

import type { CommandSpec } from '@imp/core/dispatch';
import type { ImpClient } from '@imp/core/host/client';
import type { JsonValue } from '@imp/core/idb';
import type { KeyEngine } from '@imp/core/key';
import type { ReadonlySignal } from '@imp/core/reactive';
import type { InboundSyncEvent } from '@imp/core/state';
import type { WidgetContext, WidgetManifest, WidgetRegistry } from '@imp/core/widgets';

export const DIFF_PLUGIN_NAME = 'diff' as const;
export const DIFF_WIDGET_KIND = 'diff.view' as const;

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

export interface DiffWidgetHost {
  readonly client?: Pick<ImpClient, 'fetch' | 'json' | 'resolveUrl' | 'fetchBlobObjectUrl' | 'baseUrl'>;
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

export const DIFF_VIEW_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: DIFF_WIDGET_KIND,
  title: 'Diff',
  description: 'Physical and conceptual 100%-coverage diff viewer, multi-party reviews, and comment-to-task loop.',
  icon: 'code',
  mode: 'module',
  slot: 'view',
  capabilities: Object.freeze({
    capabilities: Object.freeze([
      'ui.read',
      'ui.navigate',
      'state.read:diff',
      'state.read:tasks',
      'state.write:diff',
    ] as const),
    reads: Object.freeze(['diff', 'tasks'] as const),
    writes: Object.freeze(['diff'] as const),
  }),
});

let cachedAppMod: typeof import('./diff_app.js') | null = null;

export function registerWidgets(registry: WidgetRegistry, host?: DiffWidgetHost): void {
  registry.register(DIFF_VIEW_MANIFEST, {
    trust: 'first-party',
    replace: true,
    ...(host?.signal ? { signal: host.signal } : {}),
    factory(root: HTMLElement, ctx: WidgetContext): void | Promise<void> {
      if (ctx.signal.aborted || host?.signal?.aborted) return;
      if (cachedAppMod) {
        cachedAppMod.mountDiffView(root, ctx, host);
        return;
      }
      return import('./diff_app.js').then((mod) => {
        cachedAppMod = mod;
        if (ctx.signal.aborted || host?.signal?.aborted) return;
        mod.mountDiffView(root, ctx, host);
      });
    },
  });
}

/** Registers Diff Mode with zero primary-nav (`bottom-nav`) slots (`nav = "none"`). */
export function registerWorkbenchPlugin(wb: DiffWorkbenchHost): () => void {
  return wb.registerPlugin({ plugin: DIFF_PLUGIN_NAME, chrome: [] });
}
