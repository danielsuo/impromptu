// plugins/views/ui/index.ts — Lazy Views entry (`views.{catalog,host,dashboard,page}`, <= 960 B gz, OD-3(B)).

import type { WidgetContext, WidgetManifest, WidgetRegistry } from '@imp/core/widgets';
import type { ViewsAuxRenderContext, ViewsWidgetHost } from './views_types.js';

export type { ViewsOfflineCacheLike, ViewsWidgetHost } from './views_types.js';

export interface ViewsWorkbenchHost {
  readonly params?: { peek(): { readonly channel?: string } };
  readonly refreshPluginManifest?: () => Promise<void>;
  readonly registerPlugin: (contribution: {
    readonly plugin: 'views';
    readonly chrome?: readonly [];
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
  k = (kind: string, title: string): WidgetManifest => Object.freeze({ schemaVersion: 1, kind, title, description: title, icon: 'eye', mode: 'module', slot: 'view', capabilities: Object.freeze({ capabilities: Object.freeze(['ui.read', 'ui.navigate', 'state.read:views', 'state.write:views'] as const), reads: Object.freeze(['views'] as const), writes: Object.freeze(['views'] as const) }) }),
  l = (): Promise<CatalogMod> => Promise.all([import('./views_catalog.js'), import('./views_api.js'), import('./views_dom.js'), import('./views_model.js')]).then((m) => t = m[0]);

export const VIEWS_PLUGIN_NAME = 'views' as const,
  VIEWS_CATALOG_KIND = 'views.catalog' as const,
  VIEWS_HOST_KIND = 'views.host' as const,
  VIEWS_DASHBOARD_KIND = 'views.dashboard' as const,
  VIEWS_PAGE_KIND = 'views.page' as const,
  VIEWS_CATALOG_MANIFEST: WidgetManifest = k('views.catalog', 'Views'),
  VIEWS_HOST_MANIFEST: WidgetManifest = k('views.host', 'View'),
  VIEWS_DASHBOARD_MANIFEST: WidgetManifest = k('views.dashboard', 'Views Dashboard'),
  VIEWS_PAGE_MANIFEST: WidgetManifest = k('views.page', 'View Page');

export const registerWorkbenchPlugin = (w: ViewsWorkbenchHost): Unreg => {
    const d = (b = w).registerPlugin({ plugin: 'views', chrome: [], pageHooks: [{ id: 'views', renderAuxView: (_, c) => { l().then((m) => m.aux(q, c), () => {}); } }] });
    return () => { b === w && (b = void 0); d(); };
  },
  registerWidgets = (r: WidgetRegistry, u?: ViewsWidgetHost): void => {
    const h: ViewsWidgetHost = q = { getChannel: () => b?.params?.peek().channel, refreshPages: async () => b?.refreshPluginManifest?.(), ...u },
      s = u?.signal, n = u?.document?.defaultView?.navigator as NetNav | undefined,
      g = (m: WidgetManifest, p: () => Promise<MountMod>): void => r.register(m, { trust: 'first-party', replace: true, ...s && { signal: s }, factory: (e: HTMLElement, c: WidgetContext): void | Promise<void> => { if (!c.signal.aborted && !s?.aborted) { return t && (p as unknown) === l ? t.mount(e, c, h) : p().then((m) => { if (!c.signal.aborted && !s?.aborted) { m.mount(e, c, h); } }); } } });
    g(VIEWS_CATALOG_MANIFEST, l);
    g(VIEWS_HOST_MANIFEST, () => import('./views_host.js'));
    g(VIEWS_DASHBOARD_MANIFEST, () => import('./views_dashboard.js'));
    g(VIEWS_PAGE_MANIFEST, () => import('./views_host.js'));
    u?.nav?.onPin?.((i, p, w) => /^v_/.test(i) ? import('./views_api.js').then((m) => m.syncNav(h, i, p, w)) : void 0, s);
    u?.state && !s?.aborted && !u.document?.hidden && n?.onLine && !n.connection?.saveData && !/[23]g/.test(n.connection?.effectiveType ?? '') && l().then((m) => m.warm(h), () => {});
  };
