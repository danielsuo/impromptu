// plugins/views/ui/index.ts — Lazy Views entry (`views.{catalog,host,dashboard,page}`, <= 991 B gz, OD-3(B)).

import type { WidgetContext, WidgetManifest, WidgetRegistry } from '@imp/core/widgets';
import type { ViewsWidgetHost } from './views_types.js';

export type { ViewsOfflineCacheLike, ViewsWidgetHost } from './views_types.js';

export interface ViewsWorkbenchHost {
  readonly refreshPluginManifest?: () => Promise<void>;
  readonly registerPlugin: (contribution: {
    readonly plugin: 'views';
    readonly chrome?: readonly [];
  }) => () => void;
}

type MountFn = (root: HTMLElement, ctx: WidgetContext, host?: ViewsWidgetHost) => void;
type CatalogMod = typeof import('./views_catalog.js');
type NetNav = Navigator & {
  readonly connection?: { readonly saveData?: boolean; readonly effectiveType?: string };
};

export const VIEWS_PLUGIN_NAME = 'views' as const,
  VIEWS_CATALOG_KIND = 'views.catalog' as const,
  VIEWS_HOST_KIND = 'views.host' as const,
  VIEWS_DASHBOARD_KIND = 'views.dashboard' as const,
  VIEWS_PAGE_KIND = 'views.page' as const;

const f = Object.freeze,
  v = f([VIEWS_PLUGIN_NAME] as const),
  capabilities = f({ capabilities: f(['ui.read', 'ui.navigate', 'state.read:views', 'state.write:views'] as const), reads: v, writes: v }),
  mk = (kind: string, title: string): WidgetManifest => f({ schemaVersion: 1, kind, title, description: title, icon: 'eye', mode: 'module', slot: 'view', capabilities });

export const VIEWS_CATALOG_MANIFEST: WidgetManifest = mk(VIEWS_CATALOG_KIND, 'Views'),
  VIEWS_HOST_MANIFEST: WidgetManifest = mk(VIEWS_HOST_KIND, 'View'),
  VIEWS_DASHBOARD_MANIFEST: WidgetManifest = mk(VIEWS_DASHBOARD_KIND, 'Views Dashboard'),
  VIEWS_PAGE_MANIFEST: WidgetManifest = mk(VIEWS_PAGE_KIND, 'View Page');

let cat: CatalogMod | undefined, w0: ViewsWorkbenchHost | undefined;
const l = (): Promise<CatalogMod> => Promise.all([import('./views_catalog.js'), import('./views_api.js'), import('./views_dom.js'), import('./views_model.js')]).then(([m]) => cat = m),
  j = () => import('./views_host.js');

export function registerWidgets(r: WidgetRegistry, u?: ViewsWidgetHost): void {
  const h: ViewsWidgetHost = { ...u, refreshPages: async () => { await (u?.refreshPages ?? w0?.refreshPluginManifest)?.(); } },
    s = u?.signal, d = u?.document, n = d?.defaultView?.navigator as NetNav | undefined, q = n?.connection,
    g = <K extends string>(m: WidgetManifest, p: () => Promise<Record<K, MountFn>>, a: K): void => r.register(m, { trust: 'first-party', replace: true, ...(s && { signal: s }), factory: (e: HTMLElement, c: WidgetContext): void | Promise<void> => c.signal.aborted || s?.aborted ? void 0 : (p as unknown) === l && cat ? cat.mountViewsCatalog(e, c, h) : p().then((x) => { c.signal.aborted || s?.aborted || x[a](e, c, h); }) });
  g(VIEWS_CATALOG_MANIFEST, l, 'mountViewsCatalog');
  g(VIEWS_HOST_MANIFEST, j, 'mountViewsHost');
  g(VIEWS_DASHBOARD_MANIFEST, () => import('./views_dashboard.js'), 'mountViewsDashboard');
  g(VIEWS_PAGE_MANIFEST, j, 'mountViewsHost');
  d && u.state && !s?.aborted && !d.hidden && n?.onLine && !q?.saveData && !/2g|3g/.test(q?.effectiveType || '') && l().then((m) => m.warm(h), () => {});
}

export function registerWorkbenchPlugin(w: ViewsWorkbenchHost): () => void {
  const o = (w0 = w).registerPlugin({ plugin: VIEWS_PLUGIN_NAME, chrome: [] });
  return () => { w0 === w && (w0 = void 0); o(); };
}
