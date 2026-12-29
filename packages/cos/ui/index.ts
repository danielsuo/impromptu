// packages/cos/ui/index.ts — Lazy `imp.module@1` entry for `cos.cockpit` (zero eager reads).

import type { CommandSpec } from '@imp/core/dispatch';
import type { WidgetContext, WidgetManifest, WidgetRegistry } from '@imp/core/widgets';
import type { CosWidgetHost } from './cos_cockpit.js';

export type { CosWidgetHost } from './cos_cockpit.js';

export interface CosWorkbenchHost {
  readonly registerPlugin: (contribution: {
    readonly plugin: 'cos';
    readonly chrome?: readonly [];
    readonly commands?: readonly CommandSpec[];
  }) => () => void;
}

export const COS_PLUGIN_NAME = 'cos' as const;
export const COS_WIDGET_KIND = 'cos.cockpit' as const;

const CAPS = {
  capabilities: [
    'ui.read',
    'ui.navigate',
    'state.read:cos',
    'state.write:cos',
    'plugin.action:cos',
  ] as const,
  reads: ['cos'],
  writes: ['cos'],
};

const loadCockpit = () => import('./cos_cockpit.js');

export function registerWorkbenchPlugin(host: CosWorkbenchHost): () => void {
  return host.registerPlugin({ plugin: COS_PLUGIN_NAME, chrome: [], commands: [] });
}

export function registerWidgets(registry: WidgetRegistry, host?: CosWidgetHost): void {
  const signal = host?.signal;
  const alive = (ctx?: WidgetContext): boolean => !signal?.aborted && !ctx?.signal.aborted;
  const manifest = {
    schemaVersion: 1,
    kind: COS_WIDGET_KIND,
    title: 'Chief of Staff',
    description: 'Five-band executive attention cockpit.',
    icon: 'inbox',
    mode: 'module',
    slot: 'view',
    capabilities: CAPS,
  } as WidgetManifest;
  registry.register(
    manifest,
    {
      trust: 'first-party',
      replace: true,
      signal,
      factory: (root: HTMLElement, ctx: WidgetContext) => {
        if (!alive(ctx)) return undefined;
        return loadCockpit().then((mod) => {
          if (!alive(ctx)) return undefined;
          const handle = mod.mountCosCockpit(root, ctx, host);
          return () => handle.dispose();
        });
      },
    } as Parameters<WidgetRegistry['register']>[1],
  );
}
