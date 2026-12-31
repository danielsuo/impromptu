// packages/automations/ui/index.ts — Thin lazy entry for Automations (`automations.automations`, `/?view=automations`).
// Keeps `automations_app.js`, drawer, and Direct-Store helpers strictly out of eager boot.
// Zero cross-plugin imports; zero primary-nav (`bottom-nav`) chrome slots (specs/automations.md).

import type { ConfirmGateOptions } from '@imp/components/confirm_gate';
import type { ToastOptions } from '@imp/components/toast';
import type { ImpClient, SseOpenOptions } from '@imp/core/host/client';
import type { InboundSyncEvent } from '@imp/core/state';
import type { WidgetContext, WidgetManifest, WidgetRegistry } from '@imp/core/widgets';

export type AutomationsEventSource = ReturnType<ImpClient['openSse']>;

export type AutomationsStoreDeltaEvent = Extract<
  InboundSyncEvent,
  { readonly kind: 'delta' | 'resync' }
>;

export type AutomationsSubscribeStoreDelta = (
  listener: (ev: AutomationsStoreDeltaEvent) => void,
  signal?: AbortSignal,
) => () => void;

export interface AutomationsWidgetHost {
  readonly client?: Pick<ImpClient, 'fetch'> & {
    readonly baseUrl?: string;
    readonly openSse?: (path: string, opts?: SseOpenOptions) => AutomationsEventSource;
  };
  readonly fetch?: (url: string, init?: RequestInit) => Promise<Response>;
  readonly openSse?: (path: string, opts?: SseOpenOptions) => AutomationsEventSource;
  readonly signal?: AbortSignal;
  readonly storeId?: string;
  readonly storeBaseUrl?: string;
  readonly tenantId?: string;
  readonly viewerPrincipal?: string;
  readonly getStoreId?: () => string;
  readonly getViewerUserName?: () => string;
  readonly subscribeStoreDelta?: AutomationsSubscribeStoreDelta;
  readonly navigate?: (
    params: Record<string, unknown>,
    opts?: { readonly replace?: boolean },
  ) => void;
  readonly now?: () => number;
  readonly confirmGuardMs?: number;
  readonly confirm?: (opts: ConfirmGateOptions) => Promise<boolean>;
  readonly notify?: (opts: ToastOptions) => void;
  readonly limit?: number;
  readonly runsLimit?: number;
}

export interface AutomationsWorkbenchHost {
  readonly registerPlugin: (contribution: {
    readonly plugin: 'automations';
    readonly chrome?: readonly [];
  }) => () => void;
}

const p = 'automations' as const;
const k = 'automations.automations' as const;
const r = ['automation', 'automation_run'] as const;
const w = ['automations'] as const;

export const AUTOMATIONS_PLUGIN_NAME = p;
export const AUTOMATIONS_WIDGET_KIND = k;

export const AUTOMATIONS_VIEW_MANIFEST: WidgetManifest = {
  schemaVersion: 1,
  kind: k,
  title: 'Automations',
  description: 'Store-backed automations, Program/Agent triggers, and run history.',
  icon: 'hourglass',
  mode: 'module',
  slot: 'view',
  capabilities: {
    capabilities: [
      'ui.read',
      'ui.navigate',
      'state.read:automation',
      'state.read:automation_run',
      'state.write:automation',
      'state.write:agent_command',
    ] as const,
    reads: r,
    writes: w,
  },
};

let app: typeof import('./automations_app.js') | null = null;

export function registerWidgets(registry: WidgetRegistry, host?: AutomationsWidgetHost): void {
  const sig = host?.signal;
  registry.register(AUTOMATIONS_VIEW_MANIFEST, {
    trust: 'first-party',
    replace: true,
    ...(sig ? { signal: sig } : {}),
    factory(root: HTMLElement, ctx: WidgetContext): void | Promise<void> {
      const go = (m: typeof import('./automations_app.js')): void => {
        if (!ctx.signal.aborted && !sig?.aborted) m.mountAutomationsView(root, ctx, host);
      };
      return app ? go(app) : import('./automations_app.js').then((m) => go((app = m)));
    },
  });
}

/** Registers Automations with zero primary-nav (`bottom-nav`) slots (`nav = "none"`). */
export function registerWorkbenchPlugin(wb: AutomationsWorkbenchHost): () => void {
  return wb.registerPlugin({ plugin: p, chrome: [] });
}
