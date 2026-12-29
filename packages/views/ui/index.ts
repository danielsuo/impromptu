// packages/views/ui/index.ts — Lazy Views entry (`views.{catalog,host,dashboard,page}`, <= 960 B gz, OD-3(A)).

import type { CommandSpec } from '@imp/core/dispatch';
import type { WidgetContext, WidgetManifest, WidgetRegistry } from '@imp/core/widgets';
import type { ViewsAuxRenderContext, ViewsNavHost, ViewsWidgetHost } from './views_types.js';

export type { ViewsOfflineCacheLike, ViewsWidgetHost } from './views_types.js';

export interface ViewsWorkbenchHost {
  readonly params?: { peek(): { readonly channel?: string } };
  readonly nav?: Pick<ViewsNavHost, 'switchSlot'>;
  readonly refreshPluginManifest?: () => Promise<void>;
  readonly registerPlugin: (contribution: {
    readonly plugin: 'views';
    readonly chrome?: readonly [];
    readonly commands?: readonly CommandSpec[];
    readonly pageHooks?: readonly {
      readonly id: 'views';
      readonly renderAuxView: (el: HTMLElement, ctx: ViewsAuxRenderContext) => void;
    }[];
  }) => () => void;
}

type Unreg = () => void;
type CatalogMod = typeof import('./views_catalog.js');
type NetNav = Navigator & {
  readonly connection?: { readonly saveData?: boolean; readonly effectiveType?: string };
};

let t: CatalogMod | undefined, b: ViewsWorkbenchHost | undefined, q: ViewsWidgetHost | undefined,
  v = 'views' as const, r = [v], n = () => {},
  z = { capabilities: ['ui.read', 'ui.navigate', 'state.read:views', 'state.write:views'] as const, reads: r, writes: r },
  f = () => import('./views_api.js'),
  l = (): Promise<CatalogMod> => Promise.all([import('./views_catalog.js'), f(), import('./views_dom.js'), import('./views_model.js')]).then((m) => t = m[0]),
  x = () => import('./views_host.js');

export const VIEWS_PLUGIN_NAME = v,
  registerWorkbenchPlugin = (w: ViewsWorkbenchHost): Unreg => {
    const d = (b = w).registerPlugin({
      plugin: v, chrome: [],
      commands: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10].map((i): CommandSpec => ({
        id: v + '.switch_slot_' + i, title: 'Switch to view ' + i, description: 'Switch to view ' + i,
        door: 'two-way', capabilities: ['ui.navigate'], run: (_, c) => w.nav?.switchSlot?.(i, c.target),
      })),
      pageHooks: [{ id: v, renderAuxView: (_, c) => l().then((m) => m.aux(q, c), n) }],
    });
    return () => { b === w && (b = n() as undefined); d(); };
  },
  registerWidgets = (y: WidgetRegistry, u?: ViewsWidgetHost): void => {
    const h: ViewsWidgetHost = q = { getChannel: () => b?.params?.peek().channel, refreshPages: async () => b?.refreshPluginManifest?.(), ...u },
      s = u?.signal, d = u?.document, a = d?.defaultView?.navigator as NetNav | undefined, o = a?.connection,
      k = (c?: WidgetContext): boolean => !s?.aborted && !c?.signal.aborted,
      g = (i: string, c: string, p: () => Promise<{ readonly mount: (r: HTMLElement, c: WidgetContext, h?: ViewsWidgetHost) => void }> = x): void => y.register(
        { schemaVersion: 1, kind: v + '.' + i, title: c, description: c, icon: 'eye', mode: 'module', slot: 'view', capabilities: z } as WidgetManifest,
        { trust: 'first-party', replace: !0, signal: s, factory: (w: HTMLElement, m: WidgetContext) => k(m) ? t && p === l ? t.mount(w, m, h) : p().then((j) => k(m) && j.mount(w, m, h)) : n() } as Parameters<WidgetRegistry['register']>[1],
      );
    g('catalog', 'Views', l); g('host', 'View'); g('dashboard', 'Views Dashboard', () => import('./views_dashboard.js')); g('page', 'View Page');
    u?.registerActionExecutor?.(v + '.op', (...c) => f().then((m) => m.op(h, ...c)), s);
    u?.nav?.onPin?.((...c) => f().then((m) => m.sn(h, ...c)), s);
    u?.state && k() && !d?.hidden && a?.onLine && !o?.saveData && !/[23]g/.test(o?.effectiveType as string) && l().then((m) => m.warm(h), n);
  };
