// plugins/views/ui/index.ts — Lazy Views entry (`views.{catalog,host,dashboard,page}`, <= 960 B gz, OD-3(B)).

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
type MountFn = (root: HTMLElement, ctx: WidgetContext, host?: ViewsWidgetHost) => void;
type MountMod = { readonly mount: MountFn };
type CatalogMod = typeof import('./views_catalog.js');
type NetNav = Navigator & {
  readonly connection?: { readonly saveData?: boolean; readonly effectiveType?: string };
};

let t: CatalogMod | undefined, b: ViewsWorkbenchHost | undefined, q: ViewsWidgetHost | undefined,
  v = 'views' as const, r = [v],
  z = { capabilities: ['ui.read', 'ui.navigate', 'state.read:views', 'state.write:views'] as const, reads: r, writes: r },
  l = (): Promise<CatalogMod> => Promise.all([import('./views_catalog.js'), import('./views_api.js'), import('./views_dom.js'), import('./views_model.js')]).then((m) => t = m[0]),
  x = () => import('./views_host.js');

export const VIEWS_PLUGIN_NAME = v,
  registerWorkbenchPlugin = (w: ViewsWorkbenchHost): Unreg => {
    const d = (b = w).registerPlugin({
      plugin: v,
      chrome: [],
      commands: [...'123456789', 10].map((i): CommandSpec => ({
        id: 'views.switch_slot_' + i, title: 'Switch to view ' + i, description: 'Switch to view ' + i,
        door: 'two-way', capabilities: ['ui.navigate'], run: (_, c) => w.nav?.switchSlot?.(+i, c.target),
      })),
      pageHooks: [{ id: v, renderAuxView: (_, c) => { l().then((m) => m.aux(q, c), () => {}); } }],
    });
    return () => { b === w && (b = void 0); d(); };
  },
  registerWidgets = (y: WidgetRegistry, u?: ViewsWidgetHost): void => {
    const h: ViewsWidgetHost = q = { getChannel: () => b?.params?.peek().channel, refreshPages: async () => b?.refreshPluginManifest?.(), ...u },
      s = u?.signal, a = u?.document?.defaultView?.navigator as NetNav | undefined, o = a?.connection,
      k = (c: WidgetContext): boolean => !c.signal.aborted && !s?.aborted,
      g = (i: string, d: string, p: () => Promise<MountMod>): void => y.register(
        { schemaVersion: 1, kind: 'views.' + i, title: d, description: d, icon: 'eye', mode: 'module', slot: 'view', capabilities: z } as WidgetManifest,
        { trust: 'first-party', replace: !0, ...s && { signal: s }, factory: (c: HTMLElement, m: WidgetContext): void | Promise<void> => k(m) ? t && (p as unknown) === l ? t.mount(c, m, h) : p().then((j) => { k(m) && j.mount(c, m, h); }) : void 0 },
      );
    g('catalog', 'Views', l);
    g('host', 'View', x);
    g('dashboard', 'Views Dashboard', () => import('./views_dashboard.js'));
    g('page', 'View Page', x);
    u?.nav?.onPin?.((i, p, w) => /^v_/.test(i) ? import('./views_api.js').then((m) => m.syncNav(h, i, p, w)) : void 0, s);
    u?.state && !s?.aborted && !u.document?.hidden && a?.onLine && !o?.saveData && !/[23]g/.test(o?.effectiveType ?? '') && l().then((m) => m.warm(h), () => {});
  };
