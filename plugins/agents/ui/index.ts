// `plugins/agents/ui/` entrypoint: registers `agents.runtimes` first-party widget over
// `@imp/core/widgets` and re-exports the typed models + `<imp-agents-view>` element.

import { type ImpClient, getDefaultImpClient } from '@imp/core/host/client';
import type { JsonSchema } from '@imp/core/dispatch';
import type { Capability, CapabilityManifest } from '@imp/core/doors';
import { effect, untrack } from '@imp/core/reactive';
import type { WidgetContext, WidgetManifest, WidgetRegistry } from '@imp/core/widgets';
import {
  type AgentsTransport,
  createHttpAgentsTransport,
  isAgentsSyncAuthRequired,
  isAgentsSyncOffline,
} from './agents_model';
import { IMP_AGENTS_VIEW_TAG, ImpAgentsView, defineAgentsView } from './agents_panel';

export * from './agents_model';
export { IMP_AGENTS_VIEW_TAG, ImpAgentsView, defineAgentsView };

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
  additionalProperties: false,
  properties: frz({ session: STR, runtime: STR }),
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
}

export interface AgentsPluginWidgetHost {
  readonly client?: ImpClient;
  readonly signal?: AbortSignal;
}

export function registerAgentsWidgets(
  registry: WidgetRegistry,
  opts: RegisterAgentsWidgetsOptions = {},
): void {
  const transport = opts.transport ?? createHttpAgentsTransport(opts.client ?? getDefaultImpClient());
  registry.register(AGENTS_RUNTIMES_MANIFEST, {
    trust: 'first-party',
    allowFirstParty: true,
    replace: true,
    ...(opts.signal ? { signal: opts.signal } : {}),
    factory: (root: HTMLElement, ctx: WidgetContext) => {
      defineAgentsView();
      const doc = root.ownerDocument;
      const view = doc.createElement(IMP_AGENTS_VIEW_TAG) as ImpAgentsView;
      const sync = ctx.state?.sync;
      const sig = ctx.signal;
      view.transport = transport;
      view.isOffline = () => Boolean(opts.isOffline?.()) || isAgentsSyncOffline(sync?.peek());
      let prevStore = sync?.peek()?.storeId;
      const stopSync = sync ? effect(() => {
        const next = sync.value;
        if (sig.aborted) return;
        if (isAgentsSyncAuthRequired(next) || next?.storeId !== prevStore) {
          prevStore = next?.storeId;
          untrack(() => view.resetPending());
        }
      }) : null;
      view.onOpenSettings = (section, href) => {
        void ctx.dispatch('workbench.view.settings', { section, q: '' }).then((res) => {
          if (!res.ok && !sig.aborted) doc.defaultView?.location.assign(href);
        });
      };
      const apply = (p: Readonly<Record<string, unknown>>): void => {
        if (sig.aborted) return;
        const rt = typeof p['runtime'] === 'string' ? p['runtime'].trim() : '';
        const sid = typeof p['session'] === 'string' ? p['session'].trim() : '';
        if (rt) view.selectRuntime(rt);
        if (sid) void view.selectSession(sid);
      };
      root.replaceChildren(view);
      apply(ctx.params.peek());
      const unsub = ctx.params.subscribe(apply);
      sig.addEventListener('abort', () => {
        unsub();
        stopSync?.();
        if (view.parentNode === root) view.remove();
        view.resetPending();
      }, { once: true });
    },
  });
}

export function registerWidgets(registry: WidgetRegistry, host?: AgentsPluginWidgetHost): void {
  registerAgentsWidgets(registry, host);
}
