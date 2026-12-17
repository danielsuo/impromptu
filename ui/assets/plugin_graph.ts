/** Thin ES2022 loader bridge for `ui/widgets/plugin_graph/` (`@imp/*`). */
(() => {
  interface PluginGraphMod {
    registerPluginGraphFeature: (host: unknown) => {
      render: (mount: HTMLElement, opts: unknown) => void;
    };
  }
  const I = (): ImpApi => window.IMP!;
  const host = {
    el: <K extends keyof HTMLElementTagNameMap>(
      tag: K,
      attrs?: Record<string, string>,
      ...children: Array<Node | string | null | undefined>
    ) => I().el(tag, attrs, ...children),
  };
  type Handle = ReturnType<PluginGraphMod['registerPluginGraphFeature']>;
  let handle: Handle | null = null;
  let pending: Promise<Handle> | null = null;
  const featureUrl = '/widgets/plugin_graph/index.js';
  const load = (): Promise<Handle> => {
    if (handle) return Promise.resolve(handle);
    if (!pending) {
      pending = (import(featureUrl) as Promise<PluginGraphMod>)
        .then((m) => {
          handle = m.registerPluginGraphFeature(host);
          return handle;
        })
        .catch((err) => {
          pending = null;
          throw err;
        });
    }
    return pending;
  };
  window.IMP_PLUGIN_GRAPH = {
    render: (mount: HTMLElement, opts: unknown) => {
      if (handle) {
        handle.render(mount, opts);
        return;
      }
      void load().then((h) => h.render(mount, opts));
    },
  };
  void load().catch(() => {});
})();
