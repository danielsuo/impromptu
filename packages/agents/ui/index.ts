// `packages/agents/ui/` thin lazy entrypoint: registers `agents.runtimes` over
// `@imp/core/widgets`, lazily mounts `agents_panel.js`, and re-exports typed models.

import type { ImpClient } from '@imp/core/host/client';
import type { CommandSpec, JsonSchema } from '@imp/core/dispatch';
import type { Capability, CapabilityManifest } from '@imp/core/doors';
import type { WidgetContext, WidgetManifest, WidgetRegistry } from '@imp/core/widgets';
import type { AgentsDirectStoreConfig, AgentsTransport } from './agents_model';
import type { AgentsOfflineCacheLike } from './agents_panel';

export * from './agents_model';
export type { AgentsCachePartition, AgentsOfflineCacheLike, ImpAgentsView } from './agents_panel';

export const AGENTS_RUNTIMES_VIEW_ID = 'agents.runtimes' as const;

const frz = Object.freeze;
const READS = frz(['agents', 'quota_profiles', 'quota_snapshots', 'usage_events', 'config'] as const);
const STR = frz({ type: 'string' } as const);

export const AGENTS_RUNTIMES_CAPABILITIES: CapabilityManifest = frz({
  capabilities: frz<readonly Capability[]>([
    'ui.read',
    'ui.navigate',
    ...READS.map((r) => `state.read:${r}` as Capability),
    'plugin.action:agents',
  ]),
  reads: READS,
  writes: frz([]),
});

export const AGENTS_RUNTIMES_PARAMS_SCHEMA: JsonSchema = frz({
  type: 'object',
  additionalProperties: true,
  properties: frz({ view: STR, session: STR, runtime: STR, store: STR, selfId: STR }),
});

export const AGENTS_RUNTIMES_MANIFEST: WidgetManifest = frz({
  schemaVersion: 1,
  kind: AGENTS_RUNTIMES_VIEW_ID,
  title: 'Agent Runtimes',
  description:
    'Peer agent runtime & model picker, 1-click setup & write-only Secret Vault, inline approvals/questions/elicitations, file checkpoints & revert, and unified effective_bucket_key quota pills.',
  icon: 'terminal',
  mode: 'module',
  capabilities: AGENTS_RUNTIMES_CAPABILITIES,
  paramsSchema: AGENTS_RUNTIMES_PARAMS_SCHEMA,
});

export interface RegisterAgentsWidgetsOptions {
  readonly transport?: AgentsTransport;
  readonly client?: ImpClient;
  readonly signal?: AbortSignal;
  readonly isOffline?: () => boolean;
  readonly offlineCache?: AgentsOfflineCacheLike | null;
  readonly directStore?: boolean | AgentsDirectStoreConfig;
  readonly storeId?: string;
  readonly getStoreId?: () => string;
  readonly getViewerUserName?: () => string;
}

export interface AgentsPluginWidgetHost {
  readonly client?: ImpClient;
  readonly signal?: AbortSignal;
  readonly offlineCache?: AgentsOfflineCacheLike | null;
  readonly directStore?: boolean | AgentsDirectStoreConfig;
  readonly getStoreId?: () => string;
  readonly getViewerUserName?: () => string;
  readonly navigate?: (params: Readonly<Record<string, unknown>>, opts?: { readonly replace?: boolean }) => void;
  readonly registerCommand?: (spec: CommandSpec, signal?: AbortSignal) => (() => void) | void;
}

let cachedPanel: typeof import('./agents_panel.js') | null = null;

export function registerAgentsWidgets(
  registry: WidgetRegistry,
  opts: RegisterAgentsWidgetsOptions = {},
): void {
  registry.register(AGENTS_RUNTIMES_MANIFEST, {
    trust: 'first-party',
    allowFirstParty: true,
    replace: true,
    ...(opts.signal ? { signal: opts.signal } : {}),
    factory(root: HTMLElement, ctx: WidgetContext): void | Promise<void> {
      if (ctx.signal.aborted || opts.signal?.aborted) return;
      if (cachedPanel) { cachedPanel.mountAgentsView(root, ctx, opts); return; }
      return import('./agents_panel.js').then((mod) => {
        cachedPanel = mod;
        if (!ctx.signal.aborted && !opts.signal?.aborted) mod.mountAgentsView(root, ctx, opts);
      });
    },
  });
}

export function registerWidgets(registry: WidgetRegistry, host?: AgentsPluginWidgetHost): void {
  registerAgentsWidgets(registry, host);
  if (typeof host?.registerCommand === 'function') {
    host.registerCommand({
      id: 'agents.runtimes.open',
      title: 'Agent Runtimes',
      description: 'Open peer Agent Runtimes sessions, approvals, and checkpoints.',
      category: 'Agents',
      icon: 'terminal',
      door: 'read',
      capabilities: ['ui.navigate'],
      run: () => {
        host.navigate?.({ view: 'runtimes' });
        return { view: 'runtimes' };
      },
    }, host.signal);
  }
}
